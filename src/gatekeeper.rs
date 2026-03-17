use crate::types::TargetSnippet;
use anyhow::{Context, Result, bail};
use std::{fs, path::Path, process::Command};

pub struct Gatekeeper {
    verification_command: String,
    max_retries: usize,
}

impl Gatekeeper {
    pub fn new(verification_command: impl Into<String>) -> Self {
        Self {
            verification_command: verification_command.into(),
            max_retries: 3,
        }
    }

    pub fn run_verification(&self, cwd: &Path) -> Result<()> {
        let output = Command::new("sh")
            .arg("-c")
            .arg(&self.verification_command)
            .current_dir(cwd)
            .output()
            .context("failed to run verification command")?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            bail!("verification failed\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
        }
    }

    pub fn apply_snippet_patch(
        &self,
        snippet: &TargetSnippet,
        replacement: &str,
    ) -> Result<String> {
        let original = fs::read_to_string(&snippet.file_path)
            .with_context(|| format!("failed to read {}", snippet.file_path.display()))?;
        let patched = replace_lines(&original, snippet.line_start, snippet.line_end, replacement)?;
        fs::write(&snippet.file_path, &patched)
            .with_context(|| format!("failed to write {}", snippet.file_path.display()))?;
        Ok(original)
    }

    pub fn revert(&self, snippet: &TargetSnippet, original_content: &str) -> Result<()> {
        fs::write(&snippet.file_path, original_content)
            .with_context(|| format!("failed to revert {}", snippet.file_path.display()))
    }

    pub fn mark_failed(&self, snippet: &TargetSnippet) -> Result<()> {
        let mut content = fs::read_to_string(&snippet.file_path)
            .with_context(|| format!("failed to read {}", snippet.file_path.display()))?;
        if !content.contains("DESLOPIFY FAILED: Requires human intervention.") {
            if !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str("// DESLOPIFY FAILED: Requires human intervention.\n");
            fs::write(&snippet.file_path, content)
                .with_context(|| format!("failed to mark {}", snippet.file_path.display()))?;
        }
        Ok(())
    }

    pub fn retries(&self) -> usize {
        self.max_retries
    }
}

fn replace_lines(
    input: &str,
    start_line: usize,
    end_line: usize,
    replacement: &str,
) -> Result<String> {
    if start_line == 0 || end_line < start_line {
        bail!("invalid line range {start_line}..{end_line}");
    }

    let mut lines: Vec<&str> = input.lines().collect();
    if start_line > lines.len() + 1 || end_line > lines.len() {
        bail!("line range out of bounds");
    }

    let start_idx = start_line - 1;
    let end_idx = end_line;
    lines.splice(start_idx..end_idx, replacement.lines());

    let mut rebuilt = lines.join("\n");
    if input.ends_with('\n') {
        rebuilt.push('\n');
    }
    Ok(rebuilt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn patch_and_revert_roundtrip() {
        let dir = tempdir().expect("tempdir");
        let file = dir.path().join("file.ts");
        let mut f = fs::File::create(&file).expect("create file");
        writeln!(f, "line1\nline2\nline3").expect("write");

        let snippet = TargetSnippet {
            file_path: file.clone(),
            line_start: 2,
            line_end: 2,
            source_text: "line2".into(),
        };

        let gatekeeper = Gatekeeper::new("true");
        let original = gatekeeper
            .apply_snippet_patch(&snippet, "changed")
            .expect("patch should apply");
        let updated = fs::read_to_string(&file).expect("read updated");
        assert!(updated.contains("changed"));

        gatekeeper
            .revert(&snippet, &original)
            .expect("revert works");
        let reverted = fs::read_to_string(&file).expect("read reverted");
        assert!(reverted.contains("line2"));
    }

    #[test]
    fn verification_failure_reports_stderr() {
        let dir = tempdir().expect("tempdir");
        let gatekeeper = Gatekeeper::new("echo broken 1>&2; exit 1");
        let err = gatekeeper
            .run_verification(dir.path())
            .expect_err("should fail");
        assert!(err.to_string().contains("broken"));
    }
}
