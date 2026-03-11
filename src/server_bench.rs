use crate::config::AppConfig;
use crate::lifecycle::{iso8601_now, session_file_path, session_id_now};
use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

type AppResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Debug)]
pub struct ServerBenchOptions {
    pub session_dir: Option<PathBuf>,
    pub current: bool,
    pub base_url: String,
    pub endpoint: String,
    pub model: String,
    pub prompt: String,
    pub prompt_file: Option<PathBuf>,
    pub system_prompt: String,
    pub system_prompt_file: Option<PathBuf>,
    pub label: String,
    pub temperature: f64,
    pub max_tokens: Option<u64>,
    pub timeout_sec: u64,
}

struct ArtifactWriteInput<'a> {
    session_dir: &'a PathBuf,
    run_dir: &'a PathBuf,
    request_path: &'a PathBuf,
    response_path: &'a PathBuf,
    request_payload: &'a Value,
    response_body: &'a str,
    started_at: &'a str,
    ended_at: &'a str,
    base_url: &'a str,
    endpoint: &'a str,
    request_url: &'a str,
    requested_model: &'a str,
    model_source: &'a str,
    response_status: u16,
    temperature: f64,
    max_tokens: Option<u64>,
    label: &'a str,
    discovered_models_path: Option<&'a PathBuf>,
}

pub fn run_server_bench(cfg: &AppConfig, opts: ServerBenchOptions) -> AppResult<()> {
    cfg.ensure_dirs()?;

    let session_dir = resolve_session_dir(cfg, &opts)?;
    let bench_root = session_dir.join("server-benchmarks");
    fs::create_dir_all(&bench_root)?;

    let prompt = resolve_prompt(
        &opts.prompt,
        opts.prompt_file.as_ref(),
        "--prompt",
        "--prompt-file",
    )?;
    if prompt.trim().is_empty() {
        return Err("prompt must not be empty".into());
    }
    let system_prompt = resolve_prompt(
        &opts.system_prompt,
        opts.system_prompt_file.as_ref(),
        "--system-prompt",
        "--system-prompt-file",
    )?;

    let run_id = build_run_id(&opts.label);
    let run_dir = bench_root.join(&run_id);
    fs::create_dir_all(&run_dir)?;

    let base_url = normalize_base_url(&opts.base_url);
    let endpoint = normalize_endpoint(&opts.endpoint);
    let request_url = format!("{}{}", base_url, endpoint);
    let models_url = format!("{}/models", base_url);
    let started_at = iso8601_now();

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(opts.timeout_sec.max(1)))
        .build();

    let mut model_source = "explicit".to_string();
    let mut requested_model = opts.model.trim().to_string();
    let mut discovered_models_path: Option<PathBuf> = None;
    if requested_model.is_empty() {
        let models_response = agent.get(&models_url).call()?;
        let models_body = models_response.into_string()?;
        let models_path = run_dir.join("models.json");
        fs::write(&models_path, &models_body)?;
        discovered_models_path = Some(models_path);

        let models_json: Value = serde_json::from_str(&models_body)?;
        requested_model = first_model_id(&models_json)
            .ok_or("no model ids found at /models; pass --model explicitly")?;
        model_source = "discovered".to_string();
    }

    let mut messages = Vec::new();
    if !system_prompt.trim().is_empty() {
        messages.push(json!({
            "role": "system",
            "content": system_prompt.trim(),
        }));
    }
    messages.push(json!({
        "role": "user",
        "content": prompt,
    }));

    let mut request_payload = json!({
        "model": requested_model,
        "messages": messages,
        "temperature": opts.temperature,
        "stream": false,
    });
    if let Some(max_tokens) = opts.max_tokens {
        request_payload["max_tokens"] = json!(max_tokens);
    }

    let request_path = run_dir.join("request.json");
    let response_path = run_dir.join("response.json");

    let (response_status, response_body) = match agent
        .post(&request_url)
        .set("content-type", "application/json")
        .send_string(&serde_json::to_string(&request_payload)?)
    {
        Ok(response) => (response.status(), response.into_string()?),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string()?),
        Err(err) => return Err(err.into()),
    };

    let ended_at = iso8601_now();
    write_artifacts(ArtifactWriteInput {
        session_dir: &session_dir,
        run_dir: &run_dir,
        request_path: &request_path,
        response_path: &response_path,
        request_payload: &request_payload,
        response_body: &response_body,
        started_at: &started_at,
        ended_at: &ended_at,
        base_url: &base_url,
        endpoint: &endpoint,
        request_url: &request_url,
        requested_model: &requested_model,
        model_source: &model_source,
        response_status,
        temperature: opts.temperature,
        max_tokens: opts.max_tokens,
        label: &opts.label,
        discovered_models_path: discovered_models_path.as_ref(),
    })?;

    println!("session_dir={}", session_dir.display());
    println!("run_dir={}", run_dir.display());
    println!("request_path={}", request_path.display());
    println!("response_path={}", response_path.display());
    println!("http_status={}", response_status);
    println!("model={}", requested_model);

    if response_status >= 400 {
        return Err(format!(
            "LM Studio server returned HTTP {}; see {}",
            response_status,
            response_path.display()
        )
        .into());
    }

    Ok(())
}

fn resolve_session_dir(cfg: &AppConfig, opts: &ServerBenchOptions) -> AppResult<PathBuf> {
    match (&opts.session_dir, opts.current) {
        (Some(path), false) => Ok(path.clone()),
        (None, true) | (None, false) => {
            let raw = fs::read_to_string(session_file_path(cfg))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("no current session is recorded".into());
            }
            Ok(PathBuf::from(trimmed))
        }
        (Some(_), true) => Err("choose either --session-dir or --current, not both".into()),
    }
}

fn resolve_prompt(
    inline: &str,
    file: Option<&PathBuf>,
    inline_flag: &str,
    file_flag: &str,
) -> AppResult<String> {
    match (file, inline.trim().is_empty()) {
        (Some(path), true) => Ok(fs::read_to_string(path)?),
        (None, false) => Ok(inline.to_string()),
        (Some(_), false) => {
            Err(format!("choose either {} or {}, not both", inline_flag, file_flag).into())
        }
        (None, true) => {
            if inline_flag == "--system-prompt" {
                Ok(String::new())
            } else {
                Err(format!("missing required option {} or {}", inline_flag, file_flag).into())
            }
        }
    }
}

fn normalize_base_url(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

fn normalize_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    }
}

fn build_run_id(label: &str) -> String {
    let mut run_id = session_id_now();
    let cleaned = sanitize_label(label);
    if !cleaned.is_empty() {
        run_id.push('-');
        run_id.push_str(&cleaned);
    }
    run_id.push('-');
    run_id.push_str(&std::process::id().to_string());
    run_id
}

fn sanitize_label(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter_map(|ch| {
            if ch.is_ascii_alphanumeric() {
                Some(ch.to_ascii_lowercase())
            } else if matches!(ch, '-' | '_' | '.') {
                Some(ch)
            } else if ch.is_ascii_whitespace() {
                Some('-')
            } else {
                None
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn first_model_id(models_json: &Value) -> Option<String> {
    models_json
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| data.first())
        .and_then(|entry| entry.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn write_artifacts(input: ArtifactWriteInput<'_>) -> AppResult<()> {
    fs::write(
        input.request_path,
        serde_json::to_vec_pretty(input.request_payload)?,
    )?;
    fs::write(input.response_path, input.response_body)?;

    let response_json = serde_json::from_str::<Value>(input.response_body).ok();
    let response_model = response_json
        .as_ref()
        .and_then(|json| json.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let response_id = response_json
        .as_ref()
        .and_then(|json| json.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let usage_json = response_json
        .as_ref()
        .and_then(|json| json.get("usage"))
        .cloned()
        .unwrap_or(Value::Null);

    let mut run_info = String::new();
    run_info.push_str(&format!("started_at={}\n", input.started_at));
    run_info.push_str(&format!("ended_at={}\n", input.ended_at));
    run_info.push_str(&format!("session_dir={}\n", input.session_dir.display()));
    run_info.push_str(&format!("run_dir={}\n", input.run_dir.display()));
    run_info.push_str(&format!("base_url={}\n", input.base_url));
    run_info.push_str(&format!("endpoint={}\n", input.endpoint));
    run_info.push_str(&format!("request_url={}\n", input.request_url));
    run_info.push_str(&format!("model_requested={}\n", input.requested_model));
    run_info.push_str(&format!("model_source={}\n", input.model_source));
    run_info.push_str(&format!("http_status={}\n", input.response_status));
    run_info.push_str(&format!("temperature={}\n", input.temperature));
    if let Some(max_tokens) = input.max_tokens {
        run_info.push_str(&format!("max_tokens={}\n", max_tokens));
    }
    if !input.label.trim().is_empty() {
        run_info.push_str(&format!("label={}\n", input.label.trim()));
    }
    if !response_model.is_empty() {
        run_info.push_str(&format!("response_model={}\n", response_model));
    }
    if !response_id.is_empty() {
        run_info.push_str(&format!("response_id={}\n", response_id));
    }
    if usage_json != Value::Null {
        run_info.push_str(&format!("usage={}\n", usage_json));
    }
    if let Some(models_path) = input.discovered_models_path {
        run_info.push_str(&format!("models_path={}\n", models_path.display()));
    }
    fs::write(input.run_dir.join("run_info.txt"), run_info)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "llm-monitor-server-bench-unit-test-{}-{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn first_model_id_extracts_first_entry() {
        let json = json!({
            "data": [
                { "id": "Ministral-3-3B-Instruct-2512" },
                { "id": "fallback" }
            ]
        });
        assert_eq!(
            first_model_id(&json).as_deref(),
            Some("Ministral-3-3B-Instruct-2512")
        );
    }

    #[test]
    fn normalize_endpoint_adds_leading_slash() {
        assert_eq!(normalize_endpoint("chat/completions"), "/chat/completions");
        assert_eq!(normalize_endpoint("/chat/completions"), "/chat/completions");
    }

    #[test]
    fn write_artifacts_persists_request_response_and_metadata() {
        let temp = temp_dir();
        let session_dir = temp.join("session-a");
        let run_dir = session_dir.join("server-benchmarks").join("run-a");
        fs::create_dir_all(&run_dir).expect("create run dir");

        let request_path = run_dir.join("request.json");
        let response_path = run_dir.join("response.json");
        let models_path = run_dir.join("models.json");
        fs::write(
            &models_path,
            r#"{"data":[{"id":"Ministral-3-3B-Instruct-2512"}]}"#,
        )
        .expect("write models");

        write_artifacts(ArtifactWriteInput {
            session_dir: &session_dir,
            run_dir: &run_dir,
            request_path: &request_path,
            response_path: &response_path,
            request_payload: &json!({
                "model": "Ministral-3-3B-Instruct-2512",
                "messages": [{ "role": "user", "content": "Return ok." }],
                "temperature": 0.0,
                "stream": false
            }),
            response_body: r#"{"id":"resp-1","model":"Ministral-3-3B-Instruct-2512","usage":{"total_tokens":14}}"#,
            started_at: "2026-03-10T10:00:00-07:00",
            ended_at: "2026-03-10T10:00:01-07:00",
            base_url: "http://127.0.0.1:1234/v1",
            endpoint: "/chat/completions",
            request_url: "http://127.0.0.1:1234/v1/chat/completions",
            requested_model: "Ministral-3-3B-Instruct-2512",
            model_source: "discovered",
            response_status: 200,
            temperature: 0.0,
            max_tokens: Some(64),
            label: "baseline",
            discovered_models_path: Some(&models_path),
        })
        .expect("write artifacts");

        let request_json = fs::read_to_string(&request_path).expect("read request");
        let response_json = fs::read_to_string(&response_path).expect("read response");
        let run_info = fs::read_to_string(run_dir.join("run_info.txt")).expect("read run info");

        assert!(request_json.contains("\"model\": \"Ministral-3-3B-Instruct-2512\""));
        assert!(response_json.contains("\"id\":\"resp-1\""));
        assert!(run_info.contains("model_source=discovered"));
        assert!(run_info.contains("response_model=Ministral-3-3B-Instruct-2512"));
        assert!(run_info.contains("models_path="));
        assert!(run_info.contains("usage={\"total_tokens\":14}"));

        let _ = fs::remove_dir_all(temp);
    }
}
