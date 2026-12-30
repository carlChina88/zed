use crate::config::LauncherConfig;
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

const HOST_BRIDGE: &str = include_str!("web/host_bridge.js");
const PAGE_ADAPTER: &str = include_str!("web/page_adapter.js");
const DETAIL_ADAPTER: &str = include_str!("web/detail_adapter.js");
const PANEL_ADAPTER: &str = include_str!("web/panel_adapter.js");

static BUILD: futures::lock::Mutex<()> = futures::lock::Mutex::new(());

/// The launcher's own pages and scripts, copied by its build script to where
/// this app keeps its data so that the launcher's folder is left alone.
#[derive(Clone, Debug)]
pub struct Resources {
    pub directory: PathBuf,
    bridge: String,
    hook: String,
    clipboard: String,
}

impl Resources {
    pub async fn prepare(config: &LauncherConfig) -> Result<Self> {
        let _building = BUILD.lock().await;
        let directory = paths::data_dir().join("project_launcher").join("web");
        let output = util::command::new_command("/bin/bash")
            .arg(config.launcher_root.join("scripts/build-web.sh"))
            .arg(&directory)
            .output()
            .await
            .context("preparing the launcher's pages")?;
        anyhow::ensure!(
            output.status.success(),
            "the launcher's pages could not be prepared: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let read = |name: &str| read(&directory, name);
        Ok(Self {
            bridge: read("bridge.js")?,
            hook: keep_first_stack_frame(&read("debug-hook.js")?),
            clipboard: read("clipboard-bridge.js")?,
            directory,
        })
    }

    pub fn launcher_script(&self) -> String {
        host_bridge(&["native"]) + &self.bridge
    }

    pub fn detail_script(&self) -> String {
        host_bridge(&["native"]) + DETAIL_ADAPTER
    }

    pub fn panel_script(&self, initial_phone: &Value) -> String {
        format!(
            "{}window.initialPhone={initial_phone};\n{}\n{PANEL_ADAPTER}",
            host_bridge(&["native"]),
            self.bridge
        )
    }

    /// The hook runs only in the project's own pages, because it can read what
    /// they store and show.
    pub fn page_script(&self, origin: &str, config: &Value, throttle: &str) -> Result<String> {
        let origin = serde_json::to_string(origin)?;
        let throttle = serde_json::to_string(throttle)?;
        Ok(format!(
            "if(location.origin==={origin}){{\n{}\n{PAGE_ADAPTER}\n\
             window.launcherSetThrottle({throttle});window.launcherCEFConfig={config};\n{}\n{}\n}}",
            host_bridge(&["clipboardFiles"]),
            self.hook,
            self.clipboard,
        ))
    }
}

fn read(directory: &Path, name: &str) -> Result<String> {
    let path = directory.join(name);
    std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
}

fn host_bridge(channels: &[&str]) -> String {
    let channels = Value::from(channels.to_vec()).to_string();
    HOST_BRIDGE.replace("HOST_CHANNELS", &channels)
}

/// The hook skips the first line of a stack, which is a heading in Chromium
/// but already the place of the error in WebKit.
fn keep_first_stack_frame(hook: &str) -> String {
    hook.replace(
        "String(stack||'').split('\\n').slice(1)",
        "String(stack||'').split('\\n')",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_scripts_are_limited_to_the_project() -> Result<()> {
        let resources = Resources {
            directory: PathBuf::new(),
            bridge: String::new(),
            hook: keep_first_stack_frame("for(const f of String(stack||'').split('\\n').slice(1))"),
            clipboard: String::new(),
        };
        let script = resources.page_script("http://127.0.0.1:5173", &json!({}), "none")?;
        assert!(script.starts_with(r#"if(location.origin==="http://127.0.0.1:5173")"#));
        assert!(script.contains(r#"["clipboardFiles"]"#));
        assert!(!script.contains(".slice(1)"));
        Ok(())
    }
}
