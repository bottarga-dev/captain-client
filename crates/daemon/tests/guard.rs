//! `captain guard` as Claude Code starts it before a tool: the real program, its input and output, and a stand-in for Captain.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A folder that is not a temporary one, where deleting would be allowed.
fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/guard-tests").join(name);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder.canonicalize().unwrap()
}

/// Runs the hook the way the settings of a run spell it, and gives back its exit code and what it printed.
fn guard(folder: &Path, connection: Option<&Path>, input: &str) -> (i32, String) {
    let settings: Value = serde_json::from_str(&captain_daemon::guard::settings(Path::new(env!("CARGO_BIN_EXE_captain")), folder, "main", connection)).unwrap();
    let hook = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap();
    let mut child = Command::new("sh").args(["-c", hook]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
}

fn bash(folder: &Path, command: &str) -> String {
    json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "command": command }, "cwd": folder }).to_string()
}

fn connection(folder: &Path, port: u16) -> PathBuf {
    let file = folder.join("captain-mcp.json");
    std::fs::write(&file, json!({ "mcpServers": { "captain": { "type": "http", "url": format!("http://127.0.0.1:{port}/mcp"), "headers": { "Authorization": "Bearer captain_team_secret" } } } }).to_string()).unwrap();
    file
}

#[test]
fn a_stopped_command_becomes_a_question_and_ends_the_turn() {
    let folder = folder("asks");
    // Captain, for one request: it takes the question and says so.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connection = connection(&folder, listener.local_addr().unwrap().port());
    let captain = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (mut request, mut buffer) = (String::new(), [0; 4096]);
        loop {
            let read = stream.read(&mut buffer).unwrap();
            request += &String::from_utf8_lossy(&buffer[..read]);
            let Some((head, body)) = request.split_once("\r\n\r\n") else { continue };
            let length: usize = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse().unwrap())).unwrap();
            if body.len() >= length || read == 0 {
                break;
            }
        }
        let answer = json!({ "jsonrpc": "2.0", "id": 1, "result": { "content": [{ "type": "text", "text": "{}" }] } }).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len()).unwrap();
        request
    });
    let (code, said) = guard(&folder, Some(&connection), &bash(&folder, "cd . && sh -c 'gh pr merge 12 --squash'"));
    let said: Value = serde_json::from_str(&said).unwrap();
    assert_eq!((code, &said["hookSpecificOutput"]["permissionDecision"], &said["continue"]), (0, &json!("deny"), &json!(false)));

    let request = captain.join().unwrap();
    let (head, body) = request.split_once("\r\n\r\n").unwrap();
    assert!(head.to_lowercase().contains("authorization: bearer captain_team_secret"), "{head}");
    let asked: Value = serde_json::from_str(body).unwrap();
    assert_eq!(asked["params"]["name"], "ask_human");
    let question = asked["params"]["arguments"]["question"].as_str().unwrap();
    assert!(question.contains("merge into the default branch") && question.contains("gh pr merge 12 --squash"), "{question}");
}

#[test]
fn it_is_stopped_even_when_nobody_can_be_asked() {
    let folder = folder("alone");
    // Nothing listens here, so the question cannot be posted. The command is refused all the same, and the agent goes on without it.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let connection = connection(&folder, port);
    for connection in [Some(connection.as_path()), None] {
        let (code, said) = guard(&folder, connection, &bash(&folder, "git push --force"));
        let said: Value = serde_json::from_str(&said).unwrap();
        assert_eq!((code, &said["hookSpecificOutput"]["permissionDecision"], &said["continue"]), (0, &json!("deny"), &Value::Null));
    }
}

#[test]
fn ordinary_work_passes_and_a_broken_guard_stops_everything() {
    let folder = folder("passes");
    assert_eq!(guard(&folder, None, &bash(&folder, "git push origin HEAD:refs/heads/captain/CAP-3 && rm -rf build")), (0, String::new()));
    assert_eq!(guard(&folder, None, &json!({ "tool_name": "Read", "tool_input": { "file_path": "/etc/hosts" } }).to_string()), (0, String::new()));
    // Exit code 2 is how a hook tells Claude Code not to run the tool.
    assert_eq!(guard(&folder, None, "not what Claude Code sends").0, 2);
    let settings = captain_daemon::guard::settings(Path::new("/nowhere/captain"), &folder, "main", None);
    let hook = serde_json::from_str::<Value>(&settings).unwrap()["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().to_string();
    assert_eq!(Command::new("sh").args(["-c", &hook]).stdin(Stdio::null()).stderr(Stdio::null()).status().unwrap().code(), Some(2));
}

#[test]
fn a_command_that_cannot_be_checked_in_time_is_stopped() {
    let folder = folder("slow");
    let start = std::time::Instant::now();
    // Nested loops with far too many rounds to read, and brackets too deep to follow.
    let loops = format!("{}ls{}", "for x in 1 2 3 4 5 6 7 8 9 10; do ".repeat(12), "; done".repeat(12));
    for command in [loops, "(".repeat(500_000)] {
        assert_eq!(guard(&folder, None, &bash(&folder, &command)), (2, String::new()));
    }
    // A script that starts itself over and over is read once.
    std::fs::write(folder.join("again.sh"), format!("#!/bin/sh\n{}", "./again.sh\n".repeat(10))).unwrap();
    assert_eq!(guard(&folder, None, &bash(&folder, "./again.sh")), (0, String::new()));
    assert!(start.elapsed().as_secs() < 25, "{:?}", start.elapsed());
}
