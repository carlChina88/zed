//! Lets a program of the same user, such as a tool server of an AI agent, see and
//! operate the previews. It talks JSON over a socket, one line for each message.

use crate::{
    config::LauncherConfig,
    host,
    preview_item::{ControlTarget, ProjectPreview},
    tool_window::ToolWindow,
};
use anyhow::{Context as _, Result};
use base64::Engine as _;
use futures::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, io::BufReader};
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Global, Task, WeakEntity};
use net::async_net::{UnixListener, UnixStream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt as _, path::PathBuf, time::Duration};
use util::ResultExt as _;
use workspace::MultiWorkspace;

const ACTIVITY_DURATION: Duration = Duration::from_secs(10);
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
/// Leaves room for the images that a page gets to upload.
const MAX_REQUEST_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Activity {
    #[default]
    Idle,
    Operating,
    /// The user does not want the previews to be operated until they say so.
    Stopped,
}

#[derive(Default)]
struct Control {
    previews: Vec<WeakEntity<ProjectPreview>>,
    activity: Activity,
    idle: Option<Task<()>>,
    _server: Option<Task<()>>,
}

impl Global for Control {}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "method", rename_all = "snake_case")]
enum Request {
    /// What can be operated, and which of it is open.
    List,
    Open {
        project: String,
    },
    /// Runs the body of an async function in a page.
    Evaluate {
        project: String,
        #[serde(default)]
        target: ControlTarget,
        script: String,
    },
    /// Replies with a PNG image in base64.
    Screenshot {
        project: String,
        #[serde(default)]
        target: ControlTarget,
        width: Option<f64>,
    },
    /// Starts and stops services, and reads their logs.
    Host {
        message: Value,
    },
}

pub fn init(cx: &mut App) {
    let server = cx.spawn(async move |cx| {
        serve(cx).await.log_err();
    });
    cx.default_global::<Control>()._server = Some(server);
}

pub fn register(preview: WeakEntity<ProjectPreview>, cx: &mut App) {
    let previews = &mut cx.default_global::<Control>().previews;
    previews.retain(|preview| preview.upgrade().is_some());
    previews.push(preview);
}

pub fn activity(cx: &App) -> Activity {
    cx.try_global::<Control>()
        .map(|control| control.activity)
        .unwrap_or_default()
}

pub fn set_stopped(is_stopped: bool, cx: &mut App) {
    let activity = if is_stopped {
        Activity::Stopped
    } else {
        Activity::Idle
    };
    set_activity(activity, cx);
}

fn set_activity(activity: Activity, cx: &mut App) {
    let idle = (activity == Activity::Operating).then(|| {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(ACTIVITY_DURATION).await;
            cx.update(|cx| set_activity(Activity::Idle, cx));
        })
    });
    let control = cx.default_global::<Control>();
    control.idle = idle;
    if control.activity != activity {
        control.activity = activity;
        cx.refresh_windows();
    }
}

fn socket_path() -> PathBuf {
    paths::data_dir().join("project_launcher/control.sock")
}

async fn serve(cx: &mut AsyncApp) -> Result<()> {
    let listener = cx
        .background_spawn(async {
            let path = socket_path();
            let directory = path.parent().context("the socket has no folder")?;
            fs::create_dir_all(directory)?;
            // Only this user may reach the socket.
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
            anyhow::ensure!(
                UnixStream::connect(&path).await.is_err(),
                "another Zed already lets its previews be operated"
            );
            if path.exists() {
                fs::remove_file(&path)?;
            }
            UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))
        })
        .await?;
    loop {
        let (stream, _) = listener.accept().await?;
        cx.spawn(async move |cx| {
            answer(stream, cx).await.log_err();
        })
        .detach();
    }
}

async fn answer(stream: UnixStream, cx: &mut AsyncApp) -> Result<()> {
    let (reader, mut writer) = stream.split();
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = String::new();
        let mut limited = (&mut reader).take(MAX_REQUEST_BYTES);
        if limited.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let reply = match reply(&line, cx).await {
            Ok(result) => json!({ "result": result }),
            Err(error) => json!({ "error": format!("{error:#}") }),
        };
        let mut reply = serde_json::to_vec(&reply)?;
        reply.push(b'\n');
        writer.write_all(&reply).await?;
        writer.flush().await?;
    }
}

async fn reply(line: &str, cx: &mut AsyncApp) -> Result<Value> {
    let request: Request = serde_json::from_str(line).context("the request is not valid")?;
    let is_list = request == Request::List;
    cx.update(|cx| {
        if is_list {
            return Ok(());
        }
        anyhow::ensure!(
            activity(cx) != Activity::Stopped,
            "用户在 Zed 里按了停止，请不要再操作，等用户点「允许 AI 操作」后再继续"
        );
        set_activity(Activity::Operating, cx);
        Ok(())
    })?;
    let task = cx.update(|cx| handle(request, cx))?;
    let timeout = cx.background_executor().timer(REPLY_TIMEOUT);
    futures::pin_mut!(task, timeout);
    match futures::future::select(task, timeout).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => {
            anyhow::bail!("no answer within {} seconds", REPLY_TIMEOUT.as_secs())
        }
    }
}

fn handle(request: Request, cx: &mut App) -> Result<Task<Result<Value>>> {
    match request {
        Request::List => {
            let activity = activity(cx);
            let pages = open_previews(cx)
                .iter()
                .flat_map(|preview| preview.read(cx).describe_pages())
                .collect::<Vec<_>>();
            Ok(cx.background_spawn(async move {
                let config = LauncherConfig::load(&LauncherConfig::path())?;
                let projects = config
                    .projects
                    .iter()
                    .map(|project| {
                        json!({
                            "id": project.id,
                            "name": project.name,
                            "directory": project.directory,
                            "url": project.url,
                            "group": project.group,
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({
                    "stopped": activity == Activity::Stopped,
                    "projects": projects,
                    "pages": pages,
                }))
            }))
        }
        Request::Open { project } => {
            let config = LauncherConfig::load(&LauncherConfig::path())?;
            let index = config
                .preview_groups()
                .iter()
                .position(|group| group.projects.iter().any(|shown| shown.id == project))
                .with_context(|| format!("there is no project {project}"))?;
            open_preview(index, cx)?;
            Ok(Task::ready(Ok(Value::Null)))
        }
        Request::Evaluate {
            project,
            target,
            script,
        } => {
            let reply = find_preview(&project, cx)?
                .read(cx)
                .control_view(&project, target)?
                .call(&script)?;
            Ok(cx.background_spawn(reply))
        }
        Request::Screenshot {
            project,
            target,
            width,
        } => {
            let image = find_preview(&project, cx)?
                .read(cx)
                .control_view(&project, target)?
                .take_snapshot(width)?;
            Ok(cx.background_spawn(async move {
                let image = image.await?;
                Ok(base64::engine::general_purpose::STANDARD
                    .encode(image)
                    .into())
            }))
        }
        Request::Host { message } => Ok(cx.background_spawn(async move {
            let config = LauncherConfig::load(&LauncherConfig::path())?;
            host::request(&config, &message).await
        })),
    }
}

fn open_previews(cx: &App) -> Vec<Entity<ProjectPreview>> {
    cx.try_global::<Control>()
        .into_iter()
        .flat_map(|control| &control.previews)
        .filter_map(WeakEntity::upgrade)
        .collect()
}

fn find_preview(project: &str, cx: &App) -> Result<Entity<ProjectPreview>> {
    open_previews(cx)
        .into_iter()
        .find(|preview| preview.read(cx).contains(project))
        .with_context(|| format!("{project} is not open, open it first"))
}

fn open_preview(index: usize, cx: &mut App) -> Result<()> {
    let window = cx
        .active_window()
        .into_iter()
        .chain(cx.windows())
        .find_map(|window: AnyWindowHandle| window.downcast::<MultiWorkspace>())
        .context("Zed has no project window open")?;
    window.update(cx, |multi_workspace, window, cx| {
        multi_workspace
            .workspace()
            .clone()
            .update(cx, |workspace, cx| {
                if !ProjectPreview::activate(workspace, index, window, cx) {
                    ToolWindow::open(workspace, Some(index), window, cx);
                }
            });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_requests() -> Result<()> {
        let request: Request =
            serde_json::from_str(r#"{"method":"evaluate","project":"web","script":"return 1"}"#)?;
        assert_eq!(
            request,
            Request::Evaluate {
                project: "web".into(),
                target: ControlTarget::Page,
                script: "return 1".into(),
            }
        );
        assert!(serde_json::from_str::<Request>(r#"{"method":"other"}"#).is_err());
        Ok(())
    }
}
