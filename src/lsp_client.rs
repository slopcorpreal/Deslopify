use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReferenceLocation {
    pub file: PathBuf,
    pub line: u32,
    pub character: u32,
}

pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl LspClient {
    pub async fn start(command_line: &str, workspace_root: &Path) -> Result<Self> {
        let argv = shell_words::split(command_line).context("invalid LSP command")?;
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("LSP command is empty"))?;

        let mut child = Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(workspace_root)
            .spawn()
            .with_context(|| format!("failed to start language server {program}"))?;

        let stdin = child.stdin.take().context("failed to acquire LSP stdin")?;
        let stdout = child
            .stdout
            .take()
            .context("failed to acquire LSP stdout")?;

        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };

        let init_params = json!({
            "processId": null,
            "rootUri": format!("file://{}", workspace_root.display()),
            "capabilities": {}
        });
        client.request("initialize", init_params).await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    pub async fn find_references(
        &mut self,
        file: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<ReferenceLocation>> {
        let uri = format!("file://{}", file.display());
        let params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true }
        });

        let response = self.request("textDocument/references", params).await?;
        let mut refs = Vec::new();
        if let Some(arr) = response.as_array() {
            for item in arr {
                if let (Some(uri), Some(range)) = (item.get("uri"), item.get("range")) {
                    let file_uri = uri.as_str().unwrap_or_default();
                    let file_path = file_uri.strip_prefix("file://").unwrap_or(file_uri);
                    let start = range.get("start").and_then(|v| v.as_object());
                    refs.push(ReferenceLocation {
                        file: PathBuf::from(file_path),
                        line: start
                            .and_then(|s| s.get("line"))
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32,
                        character: start
                            .and_then(|s| s.get("character"))
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32,
                    });
                }
            }
        }
        Ok(refs)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_message(&body).await?;

        loop {
            let message = self.read_message().await?;
            if message.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = message.get("error") {
                    bail!("LSP request failed for {method}: {err}");
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        self.send_message(&body).await
    }

    async fn send_message(&mut self, value: &Value) -> Result<()> {
        let payload = serde_json::to_vec(value).context("failed to serialize JSON-RPC payload")?;
        let header = format!("Content-Length: {}\r\n\r\n", payload.len());
        self.stdin
            .write_all(header.as_bytes())
            .await
            .context("failed to write LSP header")?;
        self.stdin
            .write_all(&payload)
            .await
            .context("failed to write LSP payload")?;
        self.stdin
            .flush()
            .await
            .context("failed to flush LSP stdin")
    }

    async fn read_message(&mut self) -> Result<Value> {
        let mut content_length = None::<usize>;

        loop {
            let mut header_line = String::new();
            let bytes = self
                .stdout
                .read_line(&mut header_line)
                .await
                .context("failed to read LSP header line")?;
            if bytes == 0 {
                bail!("language server closed stdout unexpectedly");
            }
            let line = header_line.trim();
            if line.is_empty() {
                break;
            }
            if let Some(length) = line.strip_prefix("Content-Length:") {
                content_length = Some(
                    length
                        .trim()
                        .parse()
                        .context("invalid Content-Length value")?,
                );
            }
        }

        let length = content_length.context("missing Content-Length header")?;
        let mut buf = vec![0u8; length];
        self.stdout
            .read_exact(&mut buf)
            .await
            .context("failed to read LSP payload")?;
        let value: Value =
            serde_json::from_slice(&buf).context("failed to parse LSP JSON payload")?;
        Ok(value)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}
