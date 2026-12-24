//! Read-only stdio MCP server exposing the conflict workspace through the CLI.
//! Tools shell out to the same `flow` executable; token resolution stays in the CLI
//! (FORGE_TOKEN first, then the OS credential store).
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

const MAX_TOOL_TEXT: usize = 1024 * 1024;

pub fn serve(server: &str) -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in BufReader::new(stdin.lock()).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(_) => {
                write_message(&mut out, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}))?;
                continue;
            }
        };
        let Some(id) = message.get("id").cloned() else {
            // Notifications never receive a response.
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let response = match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2024-11-05");
                let protocol = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" => requested,
                    _ => "2025-06-18",
                };
                json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": protocol,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "flowstate-conflict", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "FlowState conflict workspace tools. Read tools expose candidates, diffs, PR metadata and changelog entries; submit_proposal stores an untrusted draft only. No tool commits, merges or resolves.",
                }})
            }
            "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tool_definitions()}}),
            "tools/call" => match call_tool(server, &params) {
                Ok((is_error, text)) => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": is_error,
                }}),
                Err(error) => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "content": [{"type": "text", "text": format!("tool failed: {error}")}],
                    "isError": true,
                }}),
            },
            _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}),
        };
        write_message(&mut out, &response)?;
    }
    Ok(())
}

fn write_message(out: &mut impl Write, message: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, message)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_workspaces",
            "description": "List target branches with open pull requests in one repository. Workspace keys are target branches.",
            "inputSchema": {
                "type": "object",
                "properties": {"repo": {"type": "string", "description": "owner/name"}},
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "list_candidates",
            "description": "Read the conflict workspace candidates for a target branch: open unmergeable PRs plus optional extra branch refs, with heads and changed paths.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "description": "owner/name"},
                    "target": {"type": "string"},
                    "branches": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["repo", "target"],
                "additionalProperties": false
            }
        },
        {
            "name": "read_path_at_ref",
            "description": "Read one repository path at a branch ref (text preview or metadata). Use this to see competing file versions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "description": "owner/name"},
                    "ref": {"type": "string"},
                    "path": {"type": "string"}
                },
                "required": ["repo", "ref", "path"],
                "additionalProperties": false
            }
        },
        {
            "name": "pr_metadata",
            "description": "Read pull request metadata, review state and changed paths.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "description": "owner/name"},
                    "number": {"type": "integer"}
                },
                "required": ["repo", "number"],
                "additionalProperties": false
            }
        },
        {
            "name": "submit_proposal",
            "description": "Submit an untrusted draft proposal: complete new text content for one conflicting path plus an optional short rationale. The host must review and adopt it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "description": "owner/name"},
                    "target": {"type": "string"},
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                    "rationale": {"type": "string"}
                },
                "required": ["repo", "target", "path", "content"],
                "additionalProperties": false
            }
        }
    ])
}

fn string_arg(args: &Value, key: &str, required: bool) -> Result<Option<String>> {
    match args.get(key) {
        Some(Value::String(value)) => {
            if value.contains('\0') {
                bail!("{key} contains a NUL byte");
            }
            Ok(Some(value.clone()))
        }
        Some(_) => bail!("{key} must be a string"),
        None if required => bail!("missing required argument: {key}"),
        None => Ok(None),
    }
}

fn branches_arg(args: &Value) -> Result<Vec<String>> {
    match args.get("branches") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(value) if !value.contains('\0') => Ok(value.clone()),
                _ => Err(anyhow!("branches must be branch name strings")),
            })
            .collect(),
        Some(_) => bail!("branches must be an array"),
    }
}

fn run_flow(server: &str, args: &[String], stdin: Option<&str>) -> Result<(bool, String)> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command.arg("--server").arg(server).args(args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().map_err(|error| anyhow!("cannot start flow: {error}"))?;
    if let Some(content) = stdin {
        let mut pipe = child.stdin.take().ok_or_else(|| anyhow!("stdin unavailable"))?;
        pipe.write_all(content.as_bytes())?;
        drop(pipe);
    }
    let output = child.wait_with_output()?;
    let limit = 20 * 1024 * 1024;
    if output.stdout.len() > limit || output.stderr.len() > limit {
        bail!("flow output exceeded tool limit");
    }
    if output.status.success() {
        Ok((false, String::from_utf8_lossy(&output.stdout).trim().to_owned()))
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let message = if message.is_empty() { String::from_utf8_lossy(&output.stdout).trim().to_owned() } else { message };
        Ok((true, message))
    }
}

fn call_tool(server: &str, params: &Value) -> Result<(bool, String)> {
    let name = params.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("missing tool name"))?;
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);
    if !args.is_object() && !args.is_null() {
        bail!("arguments must be an object");
    }
    let args = if args.is_null() { json!({}) } else { args };
    match name {
        "list_workspaces" => {
            let repo = string_arg(&args, "repo", true)?.unwrap_or_default();
            run_flow(server, &["conflict".into(), "workspaces".into(), "--repo".into(), repo], None)
        }
        "list_candidates" => {
            let repo = string_arg(&args, "repo", true)?.unwrap_or_default();
            let target = string_arg(&args, "target", true)?.unwrap_or_default();
            let mut argv = vec!["conflict".into(), "candidates".into(), "--repo".into(), repo, "--target".into(), target];
            for branch in branches_arg(&args)? {
                argv.push("--branch".into());
                argv.push(branch);
            }
            run_flow(server, &argv, None)
        }
        "read_path_at_ref" => {
            let repo = string_arg(&args, "repo", true)?.unwrap_or_default();
            let reference = string_arg(&args, "ref", true)?.unwrap_or_default();
            let path = string_arg(&args, "path", true)?.unwrap_or_default();
            run_flow(server, &[
                "conflict".into(), "path".into(), "--repo".into(), repo, "--ref".into(), reference, "--path".into(), path,
            ], None)
        }
        "pr_metadata" => {
            let repo = string_arg(&args, "repo", true)?.unwrap_or_default();
            let number = args.get("number").and_then(Value::as_i64).ok_or_else(|| anyhow!("number must be an integer"))?;
            run_flow(server, &[
                "conflict".into(), "pr".into(), "--repo".into(), repo, "--number".into(), number.to_string(),
            ], None)
        }
        "submit_proposal" => {
            let repo = string_arg(&args, "repo", true)?.unwrap_or_default();
            let target = string_arg(&args, "target", true)?.unwrap_or_default();
            let path = string_arg(&args, "path", true)?.unwrap_or_default();
            let content = string_arg(&args, "content", true)?.unwrap_or_default();
            let rationale = string_arg(&args, "rationale", false)?.unwrap_or_default();
            if content.len() > MAX_TOOL_TEXT {
                bail!("content exceeds 1 MiB text limit");
            }
            if rationale.len() > 2000 {
                bail!("rationale exceeds 2000 characters");
            }
            let mut argv = vec![
                "conflict".into(), "submit-proposal".into(), "--repo".into(), repo, "--target".into(), target,
                "--path".into(), path,
            ];
            if !rationale.is_empty() {
                argv.push("--rationale".into());
                argv.push(rationale);
            }
            run_flow(server, &argv, Some(&content))
        }
        other => bail!("unknown tool: {other}"),
    }
}

