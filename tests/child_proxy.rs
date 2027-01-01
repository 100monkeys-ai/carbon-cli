//! `carbon mcp proxy` of a spawned child, where the server gives no answer:
//! the harness is told that a write may have been done and which call shows
//! it, and every request it sends is answered.
#![cfg(unix)]

mod common;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Command, Stdio};

use common::{CARBON_TOOLS, Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};

/// What the proxy answers to `messages`, sent one after the other by a harness
/// whose child's token broker answers [`TOKEN`].
async fn proxied(url: &str, messages: Vec<Value>) -> Vec<Value> {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("broker.sock");
        let broker = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for stream in broker.incoming() {
                let mut stream = stream.unwrap();
                let mut asked = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut asked)
                    .unwrap();
                stream.write_all(format!("{TOKEN}\n").as_bytes()).unwrap();
            }
        });
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
            &cfg,
            format!(
                "[profiles.child]\nserver = \"{url}\"\nbroker = \"{}\"\n",
                socket.display()
            ),
        )
        .unwrap();
        let mut proxy = Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(["--profile", "child", "mcp", "proxy"])
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_INSTANCE")
            .env_remove("CARBON_SERVER")
            .env_remove("CARBON_PROFILE")
            .env_remove("CARBON_TOKEN")
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", &cfg)
            .env("CARBON_CACHE_DIR", tmp.path().join("cache"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = proxy.stdin.take().unwrap();
        for message in messages {
            stdin.write_all(format!("{message}\n").as_bytes()).unwrap();
        }
        drop(stdin);
        let out = proxy.wait_with_output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    })
    .await
    .unwrap()
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": arguments}})
}

/// The start of a harness's session: it opens one and reads the tools, which
/// the mock lists on two pages.
fn opening() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "h", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {"cursor": "page-2"}}),
    ]
}

/// The one error that answers request `id`.
fn error_of(answers: &[Value], id: u64) -> String {
    let of_it: Vec<_> = answers.iter().filter(|a| a["id"] == id).collect();
    assert_eq!(of_it.len(), 1, "{answers:?}");
    of_it[0]["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("no error: {answers:?}"))
        .to_string()
}

#[tokio::test]
async fn a_write_without_an_answer_is_sent_once_and_says_how_to_look() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .start(|_, _| {
            handler(|tool, _| match tool {
                // The server's task dies with the request in hand, which
                // closes the connection with no answer.
                "lanes.create" => panic!("the connection drops here, as this test asks"),
                "lanes.abandon" => Reply::Rpc(-32004, "the lane is closed".into(), json!({})),
                _ => Reply::Http(502, "bad gateway".into()),
            })
        })
        .await;
    let mut messages = opening();
    messages.extend([
        call(4, "snapshots.cut", json!({"name": "v1"})),
        call(5, "lanes.create", json!({"label": "x"})),
        call(
            6,
            "lanes.land",
            json!({"label": "x", "idempotency_key": "k-1"}),
        ),
        call(7, "lanes.get", json!({"label": "x"})),
        call(8, "lanes.abandon", json!({"label": "x"})),
    ]);
    let answers = proxied(&mock.url, messages).await;

    let cut = error_of(&answers, 4);
    for said in ["HTTP 502", "may have done it", "`carbon call cuts.list`"] {
        assert!(cut.contains(said), "{said}: {cut}");
    }
    let dropped = error_of(&answers, 5);
    for said in [
        "no answer came from the server",
        "may have done it",
        "`carbon call lanes.list`",
    ] {
        assert!(dropped.contains(said), "{said}: {dropped}");
    }
    let keyed = error_of(&answers, 6);
    assert!(keyed.contains("with the same idempotency_key"), "{keyed}");
    // Nothing of it for a read, nor for a write that the server refused.
    let read = error_of(&answers, 7);
    assert!(read.contains("HTTP 502"), "{read}");
    assert!(!read.contains("may have done it"), "{read}");
    assert_eq!(error_of(&answers, 8), "the lane is closed");
    assert_eq!(mock.tool_calls().len(), 5, "a call was sent again");
}

/// A server whose every answer is an event stream that says `events` and then
/// ends: as it should, or, where it `breaks`, before the length it named.
fn streaming(events: &'static str, breaks: bool) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/mcp", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            request.read_exact(&mut vec![0; length]).unwrap();
            let named = events.len() + if breaks { 100 } else { 0 };
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {named}\r\nconnection: close\r\n\r\n{events}"
            );
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    url
}

#[tokio::test]
async fn a_stream_that_breaks_or_leaves_the_answer_out_is_said_and_the_proxy_goes_on() {
    for breaks in [true, false] {
        let url = streaming(": open\n\n", breaks);
        let answers = proxied(
            &url,
            vec![
                call(1, "lanes.create", json!({"label": "x"})),
                call(2, "lanes.create", json!({"label": "y"})),
            ],
        )
        .await;
        for id in [1, 2] {
            let said = error_of(&answers, id);
            assert!(said.contains("may have done it"), "{breaks}: {said}");
        }
    }
}

#[tokio::test]
async fn an_answer_that_came_before_the_stream_broke_is_the_answer() {
    let url = streaming(
        "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}\n\n",
        true,
    );
    let answers = proxied(&url, vec![call(1, "lanes.create", json!({"label": "x"}))]).await;
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["result"], json!({"content": []}));
}
