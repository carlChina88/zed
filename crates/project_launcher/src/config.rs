use anyhow::{Context as _, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE_NAME: &str = "project_launcher.json";

#[derive(Clone, Debug, Deserialize)]
pub struct LauncherConfig {
    pub launcher_root: PathBuf,
    pub node_path: PathBuf,
    /// Where the API services publish their OpenAPI documents, used to describe
    /// the fields of requests.
    #[serde(default)]
    pub api_docs_url: Option<url::Url>,
    #[serde(default)]
    pub projects: Vec<LauncherProject>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LauncherProject {
    pub id: String,
    pub name: String,
    pub directory: PathBuf,
    #[serde(default)]
    pub url: Option<url::Url>,
    #[serde(default)]
    pub preview: PreviewKind,
    /// Projects with the same group are previewed side by side in one tab.
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewGroup {
    pub title: String,
    pub projects: Vec<LauncherProject>,
}

impl PreviewGroup {
    pub fn contains_page(&self, url: &url::Url) -> bool {
        self.projects.iter().any(|project| {
            project
                .url
                .as_ref()
                .is_some_and(|page| page.origin() == url.origin())
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    #[default]
    Desktop,
    Mobile,
}

impl LauncherConfig {
    pub fn path() -> PathBuf {
        paths::config_dir().join(CONFIG_FILE_NAME)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let content =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&content).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn preview_groups(&self) -> Vec<PreviewGroup> {
        let mut groups: Vec<PreviewGroup> = Vec::new();
        for project in &self.projects {
            let existing = groups.iter_mut().find(|group| {
                project.group.is_some()
                    && group.projects.first().map(|first| &first.group) == Some(&project.group)
            });
            if let Some(existing) = existing {
                existing.projects.push(project.clone());
            } else {
                groups.push(PreviewGroup {
                    title: project
                        .group
                        .clone()
                        .unwrap_or_else(|| project.name.clone()),
                    projects: vec![project.clone()],
                });
            }
        }
        groups
    }

    fn parse(content: &str) -> Result<Self> {
        let config: Self = serde_json::from_str(content)?;
        for project in &config.projects {
            if let Some(url) = &project.url {
                anyhow::ensure!(
                    is_loopback(url),
                    "the address of {} must be a local http address",
                    project.id
                );
            }
        }
        Ok(config)
    }
}

/// The preview runs a script that can read page data and source locations, so
/// it is limited to pages served by this machine.
pub fn is_loopback(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            Some(url::Host::Domain(domain)) => domain == "localhost",
            None => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_url(url: &str) -> String {
        format!(
            r#"{{
                "launcher_root": "/launcher",
                "node_path": "/node",
                "projects": [
                    {{ "id": "web", "name": "Web", "directory": "/web", "url": "{url}", "preview": "mobile" }}
                ]
            }}"#
        )
    }

    #[test]
    fn parses_projects() -> Result<()> {
        let config = LauncherConfig::parse(&config_with_url("http://127.0.0.1:5173/"))?;
        let project = config.projects.first().context("missing project")?;
        assert_eq!(project.preview, PreviewKind::Mobile);
        assert_eq!(project.directory, Path::new("/web"));
        Ok(())
    }

    #[test]
    fn previews_grouped_projects_together() -> Result<()> {
        let config = LauncherConfig::parse(
            r#"{
                "launcher_root": "/launcher",
                "node_path": "/node",
                "projects": [
                    { "id": "first", "name": "First", "directory": "/web", "group": "Phones" },
                    { "id": "admin", "name": "Admin", "directory": "/admin" },
                    { "id": "second", "name": "Second", "directory": "/web", "group": "Phones" },
                    { "id": "shop", "name": "Shop", "directory": "/shop" }
                ]
            }"#,
        )?;
        let groups = config
            .preview_groups()
            .into_iter()
            .map(|group| {
                let ids = group.projects.into_iter().map(|project| project.id);
                (group.title, ids.collect::<Vec<_>>().join(","))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            [
                ("Phones", "first,second"),
                ("Admin", "admin"),
                ("Shop", "shop")
            ]
            .map(|(title, ids)| (title.to_string(), ids.to_string()))
        );
        Ok(())
    }

    #[test]
    fn rejects_addresses_outside_this_machine() {
        for url in [
            "https://example.com/",
            "http://192.168.1.2:8080/",
            "http://localhost.example.com/",
            "file:///etc/passwd",
        ] {
            assert!(
                LauncherConfig::parse(&config_with_url(url)).is_err(),
                "{url} was accepted"
            );
        }
    }
}
