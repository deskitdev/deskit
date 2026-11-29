//! `dkit mcp`: Deskit as a Model Context Protocol server, so an AI assistant
//! can look at the machine and clean it on a person's behalf.
//!
//! The server speaks JSON-RPC 2.0 over stdin and stdout, one message per
//! line, and offers the engine's operations as tools. It is written by hand
//! rather than with a framework because it needs very little of the
//! protocol, and every dependency of a program that deletes files is one
//! more thing to trust.
//!
//! What an assistant can and cannot do is decided in [`tools`].

mod tools;

use std::io::{BufRead, Write};

use anyhow::Result;
use deskit_core::Env;
use serde_json::{Value, json};

use self::tools::Plans;

/// Protocol revisions this server can speak, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Told to the assistant when it connects.
const INSTRUCTIONS: &str = "\
Deskit looks at this computer and frees disk space on it. \
Reading is always safe: status, doctor, analyze, the previews, history and the keep list change nothing. \
Removing takes two steps. First call clean_preview, purge_preview or uninstall_preview and \
show the person the total, the largest groups and what each costs to get back. Only after they \
agree to that preview, call clean, purge or uninstall with the plan_token it returned. A token covers exactly what the \
preview showed, works once, and expires after ten minutes. \
To leave something out, add it to the keep list or preview again with it skipped. \
Items that rebuild themselves are freed at once. Everything else is held for 7 days and undo \
puts it back. You cannot make a removal final: only the person can, by running `dkit release` \
in their own terminal. Report sizes from these tools rather than estimating them.";

pub struct Server {
    /// Reads the machine afresh for each call, so a long-lived server sees
    /// changes to the keep list. Tests supply a home folder of their own.
    env: Box<dyn Fn() -> Result<Env>>,
    plans: Plans,
}

/// Serves until stdin closes.
pub fn run() -> Result<()> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        eprintln!(
            "dkit mcp is a server for AI assistants: it speaks the Model Context Protocol on \
             stdin and stdout.\nAdd it to an assistant as the command `dkit mcp`. Press Ctrl-C \
             to leave."
        );
    }
    let mut server = Server::new(Box::new(tools::system_env));
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        server.handle_line(&line?, &mut stdout.lock())?;
    }
    Ok(())
}

impl Server {
    pub fn new(env: Box<dyn Fn() -> Result<Env>>) -> Self {
        Self {
            env,
            plans: Plans::default(),
        }
    }

    /// Handles one incoming line, writing whatever it calls for to `out`:
    /// nothing for a notification, otherwise progress notes and one response.
    pub fn handle_line(&mut self, line: &str, out: &mut dyn Write) -> Result<()> {
        if line.trim().is_empty() {
            return Ok(());
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(e) => return send(out, &failure(Value::Null, PARSE_ERROR, &e.to_string())),
        };
        let method = message.get("method").and_then(Value::as_str);
        let (Some(method), true) = (method, message.is_object()) else {
            // A response to something we never asked, or a batch, which the
            // revisions offered here do not require.
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            if message.get("result").is_some() || message.get("error").is_some() {
                return Ok(());
            }
            return send(
                out,
                &failure(id, INVALID_REQUEST, "expected one request object"),
            );
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // No id means a notification: act on it, never answer it.
        let Some(id) = message.get("id").cloned() else {
            return Ok(());
        };

        let reply = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::definitions() })),
            "tools/call" => self.call_tool(&params, out),
            other => Err((METHOD_NOT_FOUND, format!("unknown method `{other}`"))),
        };
        match reply {
            Ok(result) => send(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            ),
            Err((code, text)) => send(out, &failure(id, code, &text)),
        }
    }

    fn call_tool(
        &mut self,
        params: &Value,
        out: &mut dyn Write,
    ) -> std::result::Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or((INVALID_PARAMS, "tools/call needs a tool `name`".to_string()))?;
        if !tools::exists(name) {
            return Err((INVALID_PARAMS, format!("unknown tool `{name}`")));
        }
        let no_arguments = json!({});
        let arguments = params.get("arguments").unwrap_or(&no_arguments);

        // A scan can outlast a client's patience. When the client asked for
        // progress, each step is reported, which also tells it we are alive.
        let token = params.pointer("/_meta/progressToken").cloned();
        let mut step = 0u64;
        let mut progress = |text: &str| {
            if let Some(token) = &token {
                step += 1;
                let note = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/progress",
                    "params": { "progressToken": token, "progress": step, "message": text },
                });
                let _ = send(out, &note);
            }
        };

        // A tool that fails has still been called correctly, so the failure
        // is a result the assistant can read and act on, not a protocol error.
        Ok(
            match tools::call(name, arguments, &*self.env, &mut self.plans, &mut progress) {
                Ok(value) => json!({
                    "content": [{ "type": "text", "text": value.to_string() }],
                    "structuredContent": value,
                    "isError": false,
                }),
                Err(error) => json!({
                    "content": [{ "type": "text", "text": format!("{error:#}") }],
                    "isError": true,
                }),
            },
        )
    }
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    // Agree to the client's revision when we know it; otherwise offer ours
    // and let the client decide whether it can go on.
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|known| Some(**known) == asked)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": {
            "name": "deskit",
            "title": "Deskit",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": INSTRUCTIONS,
    })
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Writes one message as one line. `Value`'s text form never contains a raw
/// newline, which the transport relies on.
fn send(out: &mut dyn Write, message: &Value) -> Result<()> {
    writeln!(out, "{message}")?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    pub(super) struct Home {
        _dir: tempfile::TempDir,
        pub path: PathBuf,
    }

    impl Home {
        pub fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = deskit_core::env::real_path(dir.path()).unwrap();
            Self { _dir: dir, path }
        }

        pub fn file(&self, relative: &str, len: usize) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![1u8; len]).unwrap();
            path
        }

        pub fn server(&self) -> Server {
            let home = self.path.clone();
            // The named locations the Linux and Windows rules start from,
            // which `Env::from_system` would read from the environment.
            Server::new(Box::new(move || {
                let env = Env::new(&home)
                    .with_var("XDG_CACHE_HOME", home.join(".cache"))
                    .with_var("LOCALAPPDATA", home.join("AppData/Local"))
                    .with_var("APPDATA", home.join("AppData/Roaming"))
                    // Fake apps only: never the machine's real ones.
                    .with_var("APPLICATIONS", home.join("Apps"));
                tools::env_for(env)
            }))
        }
    }

    /// Sends one message and returns every line the server wrote back.
    pub(super) fn exchange(server: &mut Server, message: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        server.handle_line(&message.to_string(), &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Calls a tool and returns its structured result, or its error text.
    pub(super) fn tool(
        server: &mut Server,
        name: &str,
        arguments: Value,
    ) -> std::result::Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        });
        let reply = exchange(server, &request).pop().unwrap();
        let result = &reply["result"];
        if result["isError"] == true {
            Err(result["content"][0]["text"].as_str().unwrap().to_string())
        } else {
            // The text form is the same data, for clients that only read text.
            let text = result["content"][0]["text"].as_str().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(text).unwrap(),
                result["structuredContent"]
            );
            Ok(result["structuredContent"].clone())
        }
    }

    #[test]
    fn handshake_agrees_a_version_and_explains_itself() {
        let mut server = Home::new().server();
        let hello = |version: &str| {
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": version, "capabilities": {} },
            })
        };
        let reply = exchange(&mut server, &hello("2025-03-26")).pop().unwrap();
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["serverInfo"]["name"], "deskit");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        let instructions = reply["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("plan_token") && instructions.contains("dkit release"));

        // A revision we do not know gets our newest, not an error.
        let reply = exchange(&mut server, &hello("2099-01-01")).pop().unwrap();
        assert_eq!(reply["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn notifications_get_no_answer_and_bad_input_gets_an_error() {
        let mut server = Home::new().server();
        let silent = [
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {} }),
            json!({ "jsonrpc": "2.0", "id": 9, "result": {} }),
        ];
        for message in &silent {
            assert!(exchange(&mut server, message).is_empty(), "{message}");
        }
        let mut out = Vec::new();
        server.handle_line("   ", &mut out).unwrap();
        assert!(out.is_empty());

        let code = |server: &mut Server, line: &str| {
            let mut out = Vec::new();
            server.handle_line(line, &mut out).unwrap();
            let reply: Value = serde_json::from_slice(&out).unwrap();
            reply["error"]["code"].as_i64().unwrap()
        };
        assert_eq!(code(&mut server, "{not json"), PARSE_ERROR);
        assert_eq!(code(&mut server, "[]"), INVALID_REQUEST);
        assert_eq!(
            code(&mut server, r#"{"jsonrpc":"2.0","id":1}"#),
            INVALID_REQUEST
        );
        assert_eq!(
            code(
                &mut server,
                r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#
            ),
            METHOD_NOT_FOUND
        );
        assert_eq!(
            code(
                &mut server,
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"release"}}"#
            ),
            INVALID_PARAMS
        );
        let ping = json!({ "jsonrpc": "2.0", "id": "a", "method": "ping" });
        let reply = exchange(&mut server, &ping).pop().unwrap();
        assert_eq!((&reply["id"], &reply["result"]), (&json!("a"), &json!({})));
    }

    #[test]
    fn every_reply_is_one_line() {
        let home = Home::new();
        home.file("code/web/package.json", 2);
        // A name with a line break in it, where the system allows one.
        let odd = if cfg!(unix) { "a\nb" } else { "a b" };
        home.file(&format!("code/web/node_modules/{odd}/index.js"), 10);
        let mut server = home.server();
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "purge_preview",
                "arguments": { "paths": [home.path.join("code")], "min_age_days": 0 },
                "_meta": { "progressToken": "p1" },
            },
        });
        let mut out = Vec::new();
        server.handle_line(&request.to_string(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        // Progress notes first, each naming the token, then the one result.
        let (result, notes) = lines.split_last().unwrap();
        assert!(!notes.is_empty());
        for (index, note) in notes.iter().enumerate() {
            assert_eq!(note["method"], "notifications/progress");
            assert_eq!(note["params"]["progressToken"], "p1");
            assert_eq!(note["params"]["progress"], index as u64 + 1);
        }
        assert_eq!(result["id"], 1);
        assert_eq!(result["result"]["isError"], false);
    }
}
