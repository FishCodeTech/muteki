use crate::agent_runtime::RuntimeError;
use serde_json::{Map, Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const THINKING_LEVELS: [&str; 7] = [
    "off",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
];

pub(crate) async fn discover(
    binary: &Path,
    envs: &[(String, String)],
    timeout_secs: u64,
) -> Result<Value, RuntimeError> {
    let cwd = tempfile::Builder::new()
        .prefix("muteki-pi-catalog-")
        .tempdir()
        .map_err(|error| RuntimeError::new("catalog_request_failed", error.to_string()))?;
    let mut command = crate::host_process::binary_command(binary)?;
    command
        .args([
            "--mode",
            "rpc",
            "--no-session",
            "--offline",
            "--no-tools",
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "--no-context-files",
        ])
        .current_dir(cwd.path())
        .env("PI_OFFLINE", "1")
        .env("PI_TELEMETRY", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|error| {
        RuntimeError::new(
            if error.kind() == std::io::ErrorKind::NotFound {
                "cli_missing"
            } else {
                "catalog_request_failed"
            },
            error.to_string(),
        )
    })?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| RuntimeError::new("catalog_request_failed", "Pi RPC stdin missing"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RuntimeError::new("catalog_request_failed", "Pi RPC stdout missing"))?;
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(stderr) = stderr {
            let mut reader = stderr.take(64 * 1024);
            let _ = reader.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let exchange = async {
        stdin
            .write_all(
                b"{\"id\":\"catalog-1\",\"type\":\"get_state\"}\n{\"id\":\"catalog-2\",\"type\":\"get_available_models\"}\n",
            )
            .await
            .map_err(|error| RuntimeError::new("catalog_request_failed", error.to_string()))?;
        stdin
            .flush()
            .await
            .map_err(|error| RuntimeError::new("catalog_request_failed", error.to_string()))?;
        let mut lines = BufReader::new(stdout).lines();
        let mut state: Option<Value> = None;
        let mut inventory: Option<Value> = None;
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|error| RuntimeError::new("catalog_request_failed", error.to_string()))?
        {
            let Ok(response) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if response["type"] != "response" {
                continue;
            }
            let Some(id) = response["id"].as_str() else {
                continue;
            };
            if response["success"] != true {
                let command_name = response["command"].as_str().unwrap_or(id);
                let message = response["error"].as_str().unwrap_or("unknown error");
                return Err(RuntimeError::new(
                    "catalog_request_failed",
                    format!("Pi RPC {command_name} failed: {message}"),
                ));
            }
            match id {
                "catalog-1" => state = Some(response["data"].clone()),
                "catalog-2" => inventory = Some(response["data"].clone()),
                _ => {}
            }
            if state.is_some() && inventory.is_some() {
                break;
            }
        }
        Ok((state, inventory))
    };

    let outcome = tokio::time::timeout(Duration::from_secs(timeout_secs), exchange)
        .await
        .map_err(|_| RuntimeError::new("timeout", "Pi RPC model discovery timed out"));
    drop(stdin);
    let _ = child.kill().await;
    let status = child.wait().await.ok();
    let stderr_text = stderr_task.await.unwrap_or_default();

    let (state, inventory) = match outcome {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return Err(error),
        Err(timeout_err) => return Err(timeout_err),
    };
    let inventory = inventory.ok_or_else(|| {
        let code = status.and_then(|s| s.code()).unwrap_or(-1);
        let detail = stderr_text.trim();
        let message = if detail.is_empty() {
            format!("Pi RPC model discovery exited ({code})")
        } else {
            format!("Pi RPC model discovery exited ({code}): {detail}")
        };
        RuntimeError::new("catalog_request_failed", message)
    })?;
    let state = state.unwrap_or(Value::Null);
    let models_array = inventory["models"].as_array().ok_or_else(|| {
        RuntimeError::new(
            "catalog_request_failed",
            "Pi RPC returned an invalid model inventory",
        )
    })?;

    let mut models = Vec::with_capacity(models_array.len());
    for model in models_array {
        let id = model["id"].as_str().unwrap_or("");
        let name = model["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(id);
        let provider = model["provider"].as_str().unwrap_or("");
        let mapping = model["thinkingLevelMap"].as_object();
        let levels: Vec<String> = if model["reasoning"] == true {
            THINKING_LEVELS
                .iter()
                .filter(|level| {
                    let entry = mapping.and_then(|m| m.get(**level));
                    let not_null = entry != Some(&Value::Null);
                    let high_defined =
                        !matches!(**level, "xhigh" | "max") || entry.is_some();
                    not_null && high_defined
                })
                .map(|level| (*level).to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let active = !state.is_null()
            && state["model"]["id"] == model["id"]
            && state["model"]["provider"] == model["provider"];
        let mut row = Map::new();
        row.insert("id".into(), model["id"].clone());
        row.insert("label".into(), json!(format!("{name} ({provider})")));
        row.insert("provider".into(), model["provider"].clone());
        row.insert("input".into(), model["input"].clone());
        row.insert("contextWindow".into(), model["contextWindow"].clone());
        row.insert("maxTokens".into(), model["maxTokens"].clone());
        row.insert("reasoning".into(), json!(model["reasoning"] == true));
        if let Some(thinking_map) = model.get("thinkingLevelMap").filter(|v| !v.is_null()) {
            row.insert("thinkingLevelMap".into(), thinking_map.clone());
        }
        row.insert("levels".into(), json!(levels));
        if active
            && let Some(default_level) = state["thinkingLevel"].as_str()
            && levels.iter().any(|level| level == default_level)
        {
            row.insert("default".into(), json!(default_level));
        }
        models.push(Value::Object(row));
    }

    Ok(json!({ "models": models }))
}
