use crate::config::LauncherConfig;
use anyhow::{Context as _, Result};
use futures::AsyncWriteExt as _;
use serde_json::Value;
use std::path::{Path, PathBuf};
use util::command::Stdio;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Sends one request to the launcher's Node host, which handles a single
/// message per process.
pub async fn request(config: &LauncherConfig, message: &Value) -> Result<Value> {
    let frame = encode_frame(message)?;
    let mut child = util::command::new_command(&config.node_path)
        .arg(config.launcher_root.join("src/host/host.cjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting the launcher host")?;

    let mut stdin = child
        .stdin
        .take()
        .context("the launcher host has no input")?;
    stdin.write_all(&frame).await?;
    stdin.flush().await?;
    drop(stdin);

    let output = child.output().await?;
    let response = decode_frame(&output.stdout).with_context(|| {
        format!(
            "the launcher host sent no valid reply: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    })?;
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        anyhow::bail!("{error}");
    }
    Ok(response)
}

fn encode_frame(message: &Value) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(message)?;
    anyhow::ensure!(
        payload.len() <= MAX_REQUEST_BYTES,
        "the launcher request is too large"
    );
    let mut frame = u32::try_from(payload.len())?.to_le_bytes().to_vec();
    frame.extend(payload);
    Ok(frame)
}

fn decode_frame(bytes: &[u8]) -> Result<Value> {
    let (length, rest) = bytes
        .split_first_chunk::<4>()
        .context("the reply is shorter than its header")?;
    let payload = rest
        .get(..u32::from_le_bytes(*length) as usize)
        .context("the reply is incomplete")?;
    Ok(serde_json::from_slice(payload)?)
}

/// Resolves a file reported by a page, which must not reach files outside the
/// project.
pub fn resolve_project_file(directory: &Path, file: &str) -> Result<PathBuf> {
    let directory = directory
        .canonicalize()
        .with_context(|| format!("finding {}", directory.display()))?;
    let path = directory
        .join(file)
        .canonicalize()
        .with_context(|| format!("finding {file}"))?;
    anyhow::ensure!(
        path.starts_with(&directory) && path.is_file(),
        "{file} is not a file in the project"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip() -> Result<()> {
        let message = json!({ "action": "list", "name": "预览" });
        assert_eq!(decode_frame(&encode_frame(&message)?)?, message);
        Ok(())
    }

    #[test]
    fn rejects_incomplete_frames() -> Result<()> {
        let frame = encode_frame(&json!({ "action": "list" }))?;
        for length in [0, 3, frame.len() - 1] {
            assert!(decode_frame(&frame[..length]).is_err());
        }
        Ok(())
    }

    #[test]
    fn keeps_files_inside_the_project() -> Result<()> {
        let root = std::env::temp_dir().join(format!("project_launcher_{}", std::process::id()));
        let project = root.join("project");
        std::fs::create_dir_all(&project)?;
        std::fs::write(project.join("page.vue"), "")?;
        std::fs::write(root.join("secret"), "")?;
        std::os::unix::fs::symlink(root.join("secret"), project.join("link"))?;

        let inside = resolve_project_file(&project, "page.vue");
        let parent = resolve_project_file(&project, "../secret");
        let link = resolve_project_file(&project, "link");
        std::fs::remove_dir_all(&root)?;

        assert!(inside.is_ok());
        assert!(parent.is_err());
        assert!(link.is_err());
        Ok(())
    }
}
