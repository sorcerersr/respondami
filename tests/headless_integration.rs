//! Integration tests for `respondami run` against a fake OpenAI-compatible
//! server built on `std::net::TcpListener` (no new dependencies).
//!
//! The server answers `GET /v1/models` and streams canned SSE completions
//! for `POST /v1/chat/completions`, or hangs in "hang mode" to exercise
//! the wall-clock timeout.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tempfile::TempDir;

const MODELS_BODY: &str = r#"{"object":"list","data":[
    {"id":"unloaded-model","object":"model","created":0,"owned_by":"fake",
     "context_length":32768,"status":{"value":"unloaded"}},
    {"id":"loaded-model","object":"model","created":0,"owned_by":"fake",
     "context_length":32768,"status":{"value":"loaded"}}
]}"#;

fn sse_body(content: &str) -> String {
    let chunk = |delta: serde_json::Value, finish: Option<&str>, usage: Option<&str>| {
        let choice = serde_json::json!({
            "index": 0,
            "delta": delta,
            "finish_reason": finish,
        });
        let mut obj = serde_json::json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "fake-model",
            "choices": [choice],
        });
        if let Some(usage) = usage {
            obj["usage"] = serde_json::from_str(usage).unwrap();
        }
        format!("data: {obj}\n\n")
    };
    let mut body = chunk(
        serde_json::json!({"role": "assistant", "content": content}),
        None,
        None,
    );
    body.push_str(&chunk(
        serde_json::json!({}),
        Some("stop"),
        Some(r#"{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}"#),
    ));
    body.push_str("data: [DONE]\n\n");
    body
}

enum Behavior {
    /// Stream a canned completion with this content.
    Respond(String),
    /// Accept the request and never respond (until the process is killed).
    Hang,
    /// Require `Authorization: Bearer <key>` on every request; answer
    /// 401 with the llama.cpp-shaped body otherwise.
    RequireKey(String),
}

struct FakeServer {
    url: String,
    handle: JoinHandle<()>,
}

impl FakeServer {
    fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let port = listener.local_addr().unwrap().port();
        let behavior = Arc::new(behavior);
        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let behavior = Arc::clone(&behavior);
                thread::spawn(move || handle_connection(stream, behavior));
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            handle,
        }
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        // The accept thread is blocked on `incoming()`; it exits with the
        // test process. Nothing to tear down explicitly.
        let _ = self.handle.thread().id();
    }
}

fn handle_connection(mut stream: TcpStream, behavior: Arc<Behavior>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
        return;
    }
    let mut content_length = 0usize;
    let mut expect_continue = false;
    let mut authorization = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed
            .strip_prefix("authorization:")
            .or_else(|| trimmed.strip_prefix("Authorization:"))
        {
            authorization = value.trim().to_string();
        }
        if let Some(value) = trimmed
            .get(.."content-length:".len())
            .filter(|prefix| prefix.eq_ignore_ascii_case("content-length:"))
            .and_then(|_| trimmed.get("content-length:".len()..))
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            content_length = value;
        }
        if trimmed
            .to_ascii_lowercase()
            .starts_with("expect: 100-continue")
        {
            expect_continue = true;
        }
    }
    if expect_continue {
        // Clients (reqwest) wait for this before sending a large body.
        if stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return;
        }
    }
    if content_length > 0 {
        let mut body = vec![0u8; content_length];
        let _ = reader.read_exact(&mut body);
    }

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    let (method, path) = match parts.as_slice() {
        [method, path, ..] => (*method, *path),
        _ => return,
    };

    if let Behavior::RequireKey(key) = behavior.as_ref()
        && authorization != format!("Bearer {key}")
    {
        let body = "{\"error\":{\"message\":\"Invalid API Key\",\"type\":\"authentication_error\",\"code\":401}}";
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        return;
    }

    if method == "GET" && path == "/v1/models" {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            MODELS_BODY.len(),
            MODELS_BODY
        );
        let _ = stream.write_all(response.as_bytes());
        return;
    }
    if method == "POST" && path.contains("chat/completions") {
        match behavior.as_ref() {
            Behavior::Respond(content) => {
                let body = sse_body(content);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Cache-Control: no-cache\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(response.as_bytes());
            }
            Behavior::RequireKey(_) => {
                let body = sse_body("ok");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Cache-Control: no-cache\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = stream.write_all(response.as_bytes());
            }
            Behavior::Hang => {
                // Hold the connection open well past any wall-clock budget
                // the test uses; the client must cancel on its own.
                thread::sleep(Duration::from_secs(60));
            }
        }
    }
}

fn write_config(dir: &Path, provider_type: &str, url: &str, model: Option<&str>) -> PathBuf {
    let mut provider = serde_json::json!({
        "type": provider_type,
        "url": url,
        "api_key": "",
    });
    if let Some(model) = model {
        provider["model"] = serde_json::json!(model);
        provider["context_window"] = serde_json::json!(32768);
    }
    let config = serde_json::json!({
        "provider": provider,
        "compaction": {},
    });
    let path = dir.join("config.json");
    std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    path
}

fn run_headless(cwd: &Path, args: &[&str]) -> std::process::Output {
    run_headless_with_key(cwd, args, None)
}

fn run_headless_with_key(cwd: &Path, args: &[&str], key: Option<&str>) -> std::process::Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_respondami"));
    command.arg("run").args(args).current_dir(cwd);
    match key {
        Some(key) => {
            command.env("RESPONDAMI_API_KEY", key);
        }
        None => {
            command.env_remove("RESPONDAMI_API_KEY");
        }
    }
    command.output().expect("spawn respondami run")
}

fn stdout_lines(output: &std::process::Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn done_event(output: &std::process::Output) -> serde_json::Value {
    stdout_lines(output)
        .into_iter()
        .find(|event| event.get("event").and_then(serde_json::Value::as_str) == Some("done"))
        .expect("done event on stdout")
}

/// Render failure diagnostics: stdout, stderr, and the tracing log file
/// the binary writes under `<cwd>/.respondami/logs/`.
fn diagnostics(cwd: &Path, output: &std::process::Output) -> String {
    let log = std::fs::read_dir(cwd.join(".respondami/logs"))
        .ok()
        .and_then(|entries| {
            entries.flatten().map(|entry| entry.path()).find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("respondami.log"))
            })
        })
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_else(|| "<no log file>".to_string());
    format!(
        "stdout: {} | stderr: {} | log tail:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        log.lines().rev().take(15).collect::<Vec<_>>().join("\n")
    )
}

#[test]
fn single_turn_exits_zero_and_emits_done() {
    let server = FakeServer::start(Behavior::Respond("Hello from the fake.".to_string()));
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "openai", &server.url, Some("fake-model"));

    let output = run_headless(
        dir.path(),
        &[
            "--task",
            "say hello",
            "--config",
            config.to_str().unwrap(),
            "--mode",
            "normal",
            "--no-global",
            "--json",
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        diagnostics(dir.path(), &output)
    );
    let events = stdout_lines(&output);
    assert!(
        events
            .iter()
            .any(|e| e.get("event").and_then(serde_json::Value::as_str) == Some("turn_started")),
        "turn_started event present"
    );
    assert_eq!(
        done_event(&output)["model"],
        "fake-model",
        "done event carries the resolved model"
    );
}

#[test]
fn second_run_with_same_session_appends() {
    let server = FakeServer::start(Behavior::Respond("ok".to_string()));
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "openai", &server.url, Some("fake-model"));
    let session = dir.path().join("session.jsonl");

    for task in ["first task", "second task"] {
        let output = run_headless(
            dir.path(),
            &[
                "--task",
                task,
                "--config",
                config.to_str().unwrap(),
                "--session",
                session.to_str().unwrap(),
                "--mode",
                "normal",
                "--no-global",
                "--json",
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "task {task}: {}",
            diagnostics(dir.path(), &output)
        );
    }

    let contents = std::fs::read_to_string(&session).unwrap();
    assert!(
        contents.contains("first task"),
        "first task persisted: {contents}"
    );
    assert!(
        contents.contains("second task"),
        "second task appended to the same session: {contents}"
    );
}

#[test]
fn autodiscovery_resolves_loaded_model() {
    let server = FakeServer::start(Behavior::Respond("ok".to_string()));
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "llamacpp", &server.url, None);

    let output = run_headless(
        dir.path(),
        &[
            "--task",
            "say ok",
            "--config",
            config.to_str().unwrap(),
            "--mode",
            "normal",
            "--no-global",
            "--json",
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        diagnostics(dir.path(), &output)
    );
    assert_eq!(
        done_event(&output)["model"],
        "loaded-model",
        "autodiscovery picks the loaded model"
    );
}

#[test]
fn autodiscovery_with_api_key_succeeds() {
    let server = FakeServer::start(Behavior::RequireKey("1234".to_string()));
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "llamacpp", &server.url, None);

    let output = run_headless_with_key(
        dir.path(),
        &[
            "--task",
            "say ok",
            "--config",
            config.to_str().unwrap(),
            "--mode",
            "normal",
            "--no-global",
            "--json",
        ],
        Some("1234"),
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        diagnostics(dir.path(), &output)
    );
    assert_eq!(done_event(&output)["model"], "loaded-model");
}

#[test]
fn autodiscovery_without_key_reports_missing_key_hint() {
    let server = FakeServer::start(Behavior::RequireKey("1234".to_string()));
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "llamacpp", &server.url, None);

    let output = run_headless(
        dir.path(),
        &[
            "--task",
            "say ok",
            "--config",
            config.to_str().unwrap(),
            "--mode",
            "normal",
            "--no-global",
            "--json",
        ],
    );

    assert_ne!(output.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no RESPONDAMI_API_KEY was captured"),
        "{}",
        diagnostics(dir.path(), &output)
    );
}

#[test]
fn hanging_endpoint_times_out_with_exit_two() {
    let server = FakeServer::start(Behavior::Hang);
    let dir = TempDir::new().unwrap();
    let config = write_config(dir.path(), "openai", &server.url, Some("fake-model"));

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_respondami"))
        .arg("run")
        .args([
            "--task",
            "never finishes",
            "--config",
            config.to_str().unwrap(),
            "--mode",
            "normal",
            "--no-global",
            // `--wall-min 0` would time out before any request
            // (pre-deadline check in `run_turn`); use a real
            // minute so the hang and the cancel path are hit.
            "--wall-min",
            "1",
        ])
        .current_dir(dir.path())
        .env_remove("RESPONDAMI_API_KEY")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn respondami run");

    let deadline = Instant::now() + Duration::from_secs(75);
    let status = loop {
        match child.try_wait().expect("poll child") {
            Some(status) => break status,
            None if Instant::now() > deadline => {
                let _ = child.kill();
                panic!("hanging endpoint did not time out within 75s");
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };
    assert_eq!(status.code(), Some(2), "wall-clock timeout exits 2");
}

#[test]
fn no_config_with_flags_exits_zero_and_writes_no_config_file() {
    let server = FakeServer::start(Behavior::Respond("Hello from the fake.".to_string()));
    let dir = TempDir::new().unwrap();

    let output = run_headless(
        dir.path(),
        &[
            "--task",
            "say hello",
            "--no-config",
            "--provider",
            "openai",
            "--base-url",
            server.url.as_str(),
            "--model",
            "fake-model",
            "--context-window",
            "65536",
            "--thinking",
            "high",
            "--mode",
            "normal",
            "--no-global",
            "--json",
        ],
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        diagnostics(dir.path(), &output)
    );
    assert_eq!(done_event(&output)["model"], "fake-model");
    // `--no-config` starts from `Config::default()` in memory only:
    // no config.json may appear in the working directory.
    assert!(
        !dir.path().join("config.json").exists(),
        "--no-config must not write a config file"
    );
    assert!(
        !dir.path().join(".config").exists(),
        "--no-config must not create a user config directory"
    );
}

#[test]
fn config_and_no_config_is_a_parse_error() {
    let dir = TempDir::new().unwrap();
    let output = run_headless(
        dir.path(),
        &["--task", "x", "--config", "c.json", "--no-config"],
    );
    assert_ne!(output.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("mutually exclusive"),
        "{}",
        diagnostics(dir.path(), &output)
    );
}
