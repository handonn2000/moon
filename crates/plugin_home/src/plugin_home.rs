pub mod scene;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use agent_spi::{AgentProfileId, ProviderAvailability, SessionSummary};
use chrono::{DateTime, Utc};
use fs::Fs;
use gpui::{
    Action, App, Context, FocusHandle, Focusable, IntoElement, KeyContext, Render, SharedString,
    Subscription, Task, TaskExt, WeakEntity, Window,
};
use ui::prelude::*;

use crate::scene::{AgentStatus, HomeAgent, HomeEvent, HomeProject, HomeScene};

pub fn init(cx: &mut App) {
    cx.on_action(|_: &moon_actions::workspace::OpenHome, cx| open_home(cx));
    cx.bind_keys([
        gpui::KeyBinding::new("enter", menu::Confirm, Some("Home")),
        gpui::KeyBinding::new("down", menu::SelectNext, Some("Home")),
        gpui::KeyBinding::new("up", menu::SelectPrevious, Some("Home")),
    ]);
}

fn open_home(cx: &mut App) {
    for window in cx.windows() {
        let Some(existing) = window.downcast::<Home>() else {
            continue;
        };
        if existing
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }
    if let Err(error) = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
        cx.new(|cx| Home::new(window, cx))
    }) {
        zlog::error!("failed to open Home: {error}");
    }
}

pub struct Home {
    focus_handle: FocusHandle,
    projects: Vec<RecentProject>,
    selected: usize,
    _recent_task: Option<Task<()>>,
    _provider_subscription: Option<Subscription>,
}

struct RecentProject {
    name: SharedString,
    paths: Vec<PathBuf>,
    opened_at: DateTime<Utc>,
    branch: Option<SharedString>,
}

impl Home {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let provider_subscription =
            match agent_harness::probe::observe_provider_status_in(window, cx, |_, cx| cx.notify())
            {
                Ok(subscription) => Some(subscription),
                Err(error) => {
                    zlog::error!("home could not subscribe to provider status: {error}");
                    None
                }
            };
        let mut home = Self {
            focus_handle,
            projects: Vec::new(),
            selected: 0,
            _recent_task: None,
            _provider_subscription: provider_subscription,
        };
        home.refresh_projects(cx);
        home
    }

    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let Some(app_state) = workspace::AppState::try_global(cx) else {
            return;
        };
        let fs = app_state.fs.clone();
        let database = workspace::WorkspaceDb::global(cx);
        self._recent_task = Some(cx.spawn(async move |this, cx| {
            let mut loaded: Vec<RecentProject> =
                match database.recent_project_workspaces(fs.as_ref()).await {
                    Ok(recent) => recent
                        .into_iter()
                        // open_paths uses local paths and cannot reconnect to a remote host.
                        .filter(|entry| {
                            matches!(
                                entry.location,
                                workspace::SerializedWorkspaceLocation::Local
                            )
                        })
                        .map(|workspace| {
                            let paths: Vec<PathBuf> =
                                workspace.paths.ordered_paths().cloned().collect();
                            let name = paths
                                .first()
                                .map(|path| project_name(path))
                                .unwrap_or_else(|| "Untitled".to_string());
                            RecentProject {
                                name: name.into(),
                                paths,
                                opened_at: workspace.timestamp,
                                branch: None,
                            }
                        })
                        .collect(),
                    Err(error) => {
                        zlog::error!("failed to load recent projects: {error}");
                        Vec::new()
                    }
                };
            loaded.sort_by_key(|project| std::cmp::Reverse(project.opened_at));
            let roots: Vec<Option<PathBuf>> = loaded
                .iter()
                .map(|project| project.paths.first().cloned())
                .collect();
            if let Err(error) = this.update(cx, |home, cx| {
                home.projects = loaded;
                home.selected = 0;
                cx.notify();
            }) {
                zlog::error!("home closed before recent projects loaded: {error}");
                return;
            }
            let mut branches = Vec::with_capacity(roots.len());
            for root in roots {
                branches.push(match root {
                    Some(root) => current_branch(fs.as_ref(), &root).await,
                    None => None,
                });
            }
            if let Err(error) = this.update(cx, |home, cx| {
                for (project, branch) in home.projects.iter_mut().zip(branches) {
                    project.branch = branch.map(SharedString::from);
                }
                cx.notify();
            }) {
                zlog::error!("home closed before project branches loaded: {error}");
            }
        }));
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get(self.selected) else {
            return;
        };
        let paths = project.paths.clone();
        let Some(app_state) = workspace::AppState::try_global(cx) else {
            zlog::error!("home could not open a project without app state");
            return;
        };
        workspace::open_paths(&paths, app_state, workspace::OpenOptions::default(), cx)
            .detach_and_log_err(cx);
    }

    fn handle_event(&mut self, event: HomeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            HomeEvent::Open(index) => {
                self.selected = index;
                self.confirm(cx);
            }
            HomeEvent::OpenFolder => {
                window.dispatch_action(workspace::Open::default().boxed_clone(), cx);
            }
            HomeEvent::CloneRepository => {
                // Clone is a workspace action, and Home is a window of its own.
                let Some(app_state) = workspace::AppState::try_global(cx) else {
                    zlog::error!("home could not clone a repository without app state");
                    return;
                };
                workspace::open_new(
                    workspace::OpenOptions::default(),
                    app_state,
                    cx,
                    |_, window, cx| window.dispatch_action(git::Clone.boxed_clone(), cx),
                )
                .detach_and_log_err(cx);
            }
            HomeEvent::NewFile => {
                window.dispatch_action(workspace::NewFile.boxed_clone(), cx);
            }
            HomeEvent::ImportSettings => {
                window.dispatch_action(workspace::welcome::ConfigureEditor.boxed_clone(), cx);
            }
        }
    }

    fn scene(&self, window: &Window, cx: &mut Context<Self>) -> HomeScene {
        let now = Utc::now();
        let pending_review = pending_review_total(&session_summaries(cx));
        let projects = self
            .projects
            .iter()
            .enumerate()
            .map(|(index, project)| HomeProject {
                name: project.name.clone(),
                branch: project.branch.clone(),
                opened_ago: (now - project.opened_at).to_std().unwrap_or_default(),
                // Sessions do not record their project, so the review waits on the project
                // reopened last.
                pending_review: if index == 0 { pending_review } else { 0 },
            })
            .collect();
        let shortcut =
            |action: &dyn Action| ui::text_for_action(action, window, cx).map(SharedString::from);
        HomeScene {
            selected: self.selected,
            open_folder_shortcut: shortcut(&workspace::Open::default()),
            home_shortcut: shortcut(&moon_actions::workspace::OpenHome),
            on_event: Some(event_handler(cx.weak_entity())),
            ..HomeScene::new(projects, home_agents(cx))
        }
    }
}

fn event_handler(home: WeakEntity<Home>) -> scene::EventHandler {
    Rc::new(move |event, window, cx| {
        let event = event.clone();
        if let Err(error) = home.update(cx, |home, cx| home.handle_event(event, window, cx)) {
            zlog::error!("home closed before it handled a click: {error}");
        }
    })
}

/// Reads the checked-out branch from `.git/HEAD`, following a worktree's `.git` file.
async fn current_branch(fs: &dyn Fs, root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    let head = match fs.load(&dot_git.join("HEAD")).await {
        Ok(head) => head,
        Err(_) => {
            let pointer = fs.load(&dot_git).await.ok()?;
            let git_dir = pointer.trim().strip_prefix("gitdir:")?.trim();
            let git_dir = root.join(git_dir);
            fs.load(&git_dir.join("HEAD")).await.ok()?
        }
    };
    branch_from_head(&head)
}

pub fn branch_from_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        return Some(
            reference
                .strip_prefix("refs/heads/")
                .unwrap_or(reference)
                .to_string(),
        );
    }
    let is_commit = head.len() >= 7 && head.chars().all(|character| character.is_ascii_hexdigit());
    is_commit.then(|| head.chars().take(7).collect())
}

fn session_summaries(cx: &App) -> Vec<SessionSummary> {
    agent_spi::session_directory(cx)
        .map(|directory| directory.read(cx).0.sessions(cx))
        .unwrap_or_default()
}

fn home_agents(cx: &App) -> Vec<HomeAgent> {
    let Some(source) = agent_spi::provider_status(cx) else {
        return Vec::new();
    };
    source
        .all()
        .into_iter()
        .filter_map(|(id, availability)| home_agent(&id, &availability))
        .collect()
}

pub fn home_agent(id: &AgentProfileId, availability: &ProviderAvailability) -> Option<HomeAgent> {
    let status = match availability {
        ProviderAvailability::Ready { .. } => AgentStatus::Ready,
        ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion => {
            AgentStatus::Detecting
        }
        ProviderAvailability::NeedsAuth { .. } => AgentStatus::SignIn,
        ProviderAvailability::NeedsKey => AgentStatus::NeedsKey,
        ProviderAvailability::Outdated { .. } => AgentStatus::Outdated,
        ProviderAvailability::NotInstalled { .. } => AgentStatus::NotInstalled,
        ProviderAvailability::Error { .. } => AgentStatus::Failed,
        // The person turned this agent away during onboarding.
        ProviderAvailability::Skipped => return None,
    };
    let id = id.as_str();
    Some(HomeAgent {
        id: SharedString::from(id.to_string()),
        name: SharedString::from(provider_label(id).to_string()),
        icon: provider_icon(id),
        status,
    })
}

pub fn provider_label(id: &str) -> &str {
    match id {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "grok" => "Grok",
        "dsh-native" => "DeepSeek",
        other => other,
    }
}

pub fn provider_icon(id: &str) -> IconName {
    match id {
        "claude-code" => IconName::AgentClaude,
        "codex" => IconName::AgentCodex,
        "antigravity" => IconName::AgentAntigravity,
        "opencode" => IconName::AgentOpencode,
        "grok" => IconName::AgentGrok,
        "dsh-native" => IconName::AgentDeepSeek,
        _ => IconName::AgentBot,
    }
}

pub fn pending_review_total(sessions: &[SessionSummary]) -> usize {
    sessions.iter().map(|session| session.pending_review).sum()
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

impl Focusable for Home {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = self.scene(window, cx);
        div()
            .key_context({
                let mut context = KeyContext::new_with_defaults();
                context.add("Home");
                context
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| {
                if this.projects.is_empty() {
                    return;
                }
                this.selected = this
                    .selected
                    .saturating_add(1)
                    .min(this.projects.len().saturating_sub(1));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.selected = this.selected.saturating_sub(1);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.confirm(cx)))
            .child(scene)
    }
}

#[cfg(test)]
mod tests {
    use agent_spi::{AgentProfileId, SessionHandle, SessionPhase, SessionSummary};
    use gpui::{SharedString, TestAppContext};

    use super::*;

    #[test]
    fn alt_cmd_o_is_bound_to_open_home() {
        let keymap = include_str!("../../../assets/keymaps/default-macos.json");
        assert!(keymap.contains("\"alt-cmd-o\": \"workspace::OpenHome\""));
    }

    #[gpui::test]
    fn alt_cmd_o_opens_one_home_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
            cx.dispatch_action(&moon_actions::workspace::OpenHome);
            cx.dispatch_action(&moon_actions::workspace::OpenHome);
        });
        cx.run_until_parked();
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        assert!(windows[0].downcast::<Home>().is_some());
    }

    #[test]
    fn pending_review_total_hides_a_zero_badge() {
        assert_eq!(pending_review_total(&[]), 0);
        let quiet = summary("codex", 0);
        assert_eq!(pending_review_total(&[quiet]), 0);
        let waiting = summary("claude-code", 2);
        let other = summary("grok", 0);
        assert_eq!(pending_review_total(&[waiting, other]), 2);
    }

    #[test]
    fn branch_comes_from_head() {
        assert_eq!(
            branch_from_head("ref: refs/heads/main\n").as_deref(),
            Some("main")
        );
        assert_eq!(
            branch_from_head("ref: refs/heads/moon/phase-3-home").as_deref(),
            Some("moon/phase-3-home")
        );
        assert_eq!(
            branch_from_head("d5cec2512ab0c9f3e4a1b2c3d4e5f60718293a4b\n").as_deref(),
            Some("d5cec25")
        );
        assert_eq!(branch_from_head(""), None);
        assert_eq!(branch_from_head("not a head"), None);
    }

    #[test]
    fn agent_rows_follow_real_provider_status() {
        let agent = |availability| home_agent(&AgentProfileId::new("antigravity"), &availability);
        let ready = agent(ProviderAvailability::Ready {
            version: None,
            account_masked: None,
        });
        assert_eq!(ready.map(|agent| agent.status), Some(AgentStatus::Ready));
        let sign_in = agent(ProviderAvailability::NeedsAuth {
            login_command: None,
        });
        assert_eq!(
            sign_in.as_ref().map(|agent| agent.status),
            Some(AgentStatus::SignIn)
        );
        assert_eq!(
            sign_in.map(|agent| agent.status.avatar_state()),
            Some(ui::AgentAvatarState::NeedsYou)
        );
        assert_eq!(agent(ProviderAvailability::Skipped), None);
    }

    fn summary(provider: &str, pending_review: usize) -> SessionSummary {
        SessionSummary {
            handle: SessionHandle(SharedString::from(provider)),
            provider: AgentProfileId::new(provider),
            title: "session".into(),
            phase: SessionPhase::Ready,
            pending_review,
            finished_while_away: false,
        }
    }
}
