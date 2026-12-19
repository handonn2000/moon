use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, BoxShadow, FontWeight, Hsla, IntoElement, PathBuilder, Role, Window, canvas,
    linear_color_stop, linear_gradient, point, relative,
};
use ui::{
    AgentAvatar, AgentAvatarSize, AgentAvatarState, ButtonLike, EmptyState, EmptyStateIllustration,
    Kbd, MoonElevationLevel, moon_elevated_shadows, prelude::*,
};

/// At most this many recent projects become stars; the rest stay in the RECENT list.
pub const MAX_STARS: usize = 8;
const RIGHT_COLUMN_WIDTH: f32 = 360.0;
const SKY_HEIGHT: f32 = 300.0;
/// The card lays the stars out on a 720×300 canvas; x scales with the sky's width.
const SKY_DESIGN_WIDTH: f32 = 720.0;
/// Rows the RECENT list shows before it scrolls, so AGENTS and the tip keep their room.
const VISIBLE_RECENT_ROWS: usize = 4;
const LIST_ROW_HEIGHT: f32 = 36.0;
const COLUMN_GAP: f32 = 14.0;
const STAR_PADDING_LEFT: f32 = 8.0;

/// Star centres on the 720×300 design canvas, most recent first. The first five are the card's.
pub const STAR_POSITIONS: [(f32, f32); MAX_STARS] = [
    (300.0, 150.0),
    (120.0, 90.0),
    (470.0, 80.0),
    (600.0, 190.0),
    (250.0, 240.0),
    (470.0, 245.0),
    (80.0, 200.0),
    (360.0, 40.0),
];

/// The star each star's dotted line runs to; the card draws 1–0, 0–2, 2–3 and 0–4.
const STAR_PARENTS: [usize; MAX_STARS] = [0, 0, 0, 2, 0, 4, 1, 2];

#[derive(Clone, Debug, PartialEq)]
pub enum HomeEvent {
    Open(usize),
    OpenFolder,
    CloneRepository,
    NewFile,
    ImportSettings,
}

pub type EventHandler = Rc<dyn Fn(&HomeEvent, &mut Window, &mut App)>;

fn emit(
    handler: &Option<EventHandler>,
    event: HomeEvent,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let handler = handler.clone();
    move |_, window, cx| {
        if let Some(handler) = &handler {
            handler(&event, window, cx);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HomeProject {
    pub name: SharedString,
    pub branch: Option<SharedString>,
    /// Time since the project was last opened.
    pub opened_ago: Duration,
    pub pending_review: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentStatus {
    Ready,
    Detecting,
    SignIn,
    NeedsKey,
    Outdated,
    NotInstalled,
    Failed,
}

impl AgentStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Detecting => "Checking…",
            Self::SignIn => "▲ Sign in",
            Self::NeedsKey => "▲ Add key",
            Self::Outdated => "▲ Update",
            Self::NotInstalled => "Not installed",
            Self::Failed => "Failed",
        }
    }

    pub fn avatar_state(self) -> AgentAvatarState {
        match self {
            Self::Ready => AgentAvatarState::Idle,
            Self::SignIn | Self::NeedsKey | Self::Outdated => AgentAvatarState::NeedsYou,
            Self::Failed => AgentAvatarState::Error,
            Self::Detecting | Self::NotInstalled => AgentAvatarState::Paused,
        }
    }

    fn color(self, cx: &App) -> Hsla {
        match self {
            Self::SignIn | Self::NeedsKey | Self::Outdated => cx.theme().status().warning,
            Self::Failed => cx.theme().status().error,
            Self::Ready | Self::Detecting | Self::NotInstalled => {
                cx.theme().colors().text_placeholder
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HomeAgent {
    pub id: SharedString,
    pub name: SharedString,
    pub icon: IconName,
    pub status: AgentStatus,
}

/// "12 min ago", "yesterday", "last week": the meta line under a star.
pub fn relative_time(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    match days {
        0 if minutes == 0 => "just now".to_string(),
        0 if hours == 0 => format!("{minutes} min ago"),
        0 if hours == 1 => "1 hour ago".to_string(),
        0 => format!("{hours} hours ago"),
        1 => "yesterday".to_string(),
        2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_string(),
        14..=29 => format!("{} weeks ago", days / 7),
        30..=59 => "last month".to_string(),
        60..=364 => format!("{} months ago", days / 30),
        365..=729 => "last year".to_string(),
        _ => format!("{} years ago", days / 365),
    }
}

/// "12m", "1d", "1w": the time at the end of a RECENT row.
pub fn short_relative_time(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    match days {
        0 if minutes == 0 => "now".to_string(),
        0 if hours == 0 => format!("{minutes}m"),
        0 => format!("{hours}h"),
        1..=6 => format!("{days}d"),
        7..=29 => format!("{}w", days / 7),
        30..=364 => format!("{}mo", days / 30),
        _ => format!("{}y", days / 365),
    }
}

/// "2 agents idle" in the line under the title.
pub fn idle_agents_line(agents: &[HomeAgent]) -> String {
    match agents
        .iter()
        .filter(|agent| agent.status == AgentStatus::Ready)
        .count()
    {
        0 => "no agents idle".to_string(),
        1 => "1 agent idle".to_string(),
        count => format!("{count} agents idle"),
    }
}

/// The meta line under a star: branch and pending review only on the lit star, as in the card.
pub fn star_meta(project: &HomeProject, lit: bool) -> String {
    let mut parts = Vec::new();
    if lit && let Some(branch) = &project.branch {
        parts.push(branch.to_string());
    }
    parts.push(relative_time(project.opened_ago));
    if lit && project.pending_review > 0 {
        parts.push(format!("◐ {} to review", project.pending_review));
    }
    parts.join(" · ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StarKind {
    /// The selected star: an elevated card around an `accent-human` dot.
    Lit,
    /// One of the three most recent projects: a 12px `text-primary` dot.
    Bright,
    /// Older projects: an 8px `text-secondary` dot.
    Faint,
}

pub fn star_kind(index: usize, selected: usize) -> StarKind {
    if index == selected {
        StarKind::Lit
    } else if index < 3 {
        StarKind::Bright
    } else {
        StarKind::Faint
    }
}

/// Everything the Home window draws, as plain data, so the visual tests can render it without a
/// workspace database or agent probes.
#[derive(IntoElement)]
pub struct HomeScene {
    /// Most recently opened first.
    pub projects: Vec<HomeProject>,
    pub agents: Vec<HomeAgent>,
    pub selected: usize,
    /// "⌘O", next to Open folder and in the empty sky.
    pub open_folder_shortcut: Option<SharedString>,
    /// "⌥⌘O", in the tip.
    pub home_shortcut: Option<SharedString>,
    pub on_event: Option<EventHandler>,
}

impl HomeScene {
    pub fn new(projects: Vec<HomeProject>, agents: Vec<HomeAgent>) -> Self {
        Self {
            projects,
            agents,
            selected: 0,
            open_folder_shortcut: None,
            home_shortcut: None,
            on_event: None,
        }
    }
}

/// Words of running text and keycaps that wrap together, the way inline `<span class="m-kbd">`
/// flows in the card.
enum Inline {
    Text(&'static str),
    Key(SharedString),
}

fn inline_flow(parts: Vec<Inline>) -> gpui::Div {
    h_flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(3.))
        .children(parts.into_iter().flat_map(|part| {
            match part {
                Inline::Text(text) => text
                    .split_whitespace()
                    .map(|word| div().child(word).into_any_element())
                    .collect::<Vec<_>>(),
                Inline::Key(keys) => vec![Kbd::new(keys).into_any_element()],
            }
        }))
}

fn title(cx: &App) -> impl IntoElement {
    h_flex()
        .font_family(SharedString::new_static("Instrument Serif"))
        .text_size(px(40.))
        .line_height(px(48.))
        .text_color(cx.theme().colors().text)
        .child("The sky is where ")
        .child(
            div()
                .italic()
                .text_color(cx.theme().colors().text_muted)
                .child("you left it."),
        )
}

fn subtitle(project: &HomeProject, agents: &[HomeAgent], cx: &App) -> impl IntoElement {
    h_flex()
        .mt(px(6.))
        .gap(px(4.))
        .items_center()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(cx.theme().colors().text_muted)
        .child("Reopen")
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(project.name.clone()),
        )
        .child("·")
        .child(idle_agents_line(agents))
        .child("·")
        .child(Kbd::new("↵"))
}

fn sky_background(cx: &App) -> gpui::Background {
    let moon = cx.theme().moon();
    // GPUI has no radial gradient; a diagonal from the card's lit top-left reads the same.
    linear_gradient(
        150.,
        linear_color_stop(moon.surface_panel, 0.0),
        linear_color_stop(moon.surface_sunken, 0.9),
    )
}

fn sky_box() -> gpui::Stateful<gpui::Div> {
    div()
        .id("home-constellation")
        .relative()
        .flex_none()
        .h(px(SKY_HEIGHT))
        .w_full()
        .rounded(px(22.))
}

fn constellation_lines(count: usize, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = f32::from(bounds.size.width) / SKY_DESIGN_WIDTH;
            let at = |(x, y): (f32, f32)| {
                point(bounds.origin.x + px(x * scale), bounds.origin.y + px(y))
            };
            for index in 1..count.min(MAX_STARS) {
                let mut line = PathBuilder::stroke(px(1.)).dash_array(&[px(2.), px(4.)]);
                line.move_to(at(STAR_POSITIONS[STAR_PARENTS[index]]));
                line.line_to(at(STAR_POSITIONS[index]));
                if let Ok(path) = line.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .absolute()
    .size_full()
}

fn ring(color: Hsla) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(4.),
        inset: false,
    }]
}

fn star(scene: &HomeScene, index: usize, project: &HomeProject, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let kind = star_kind(index, scene.selected);
    let (dot_size, dot_color, dot_ring) = match kind {
        StarKind::Lit => (12.0, moon.accent_human, Some(moon.focus_glow)),
        StarKind::Bright => (12.0, colors.text, Some(moon.accent_human_subtle)),
        StarKind::Faint => (8.0, colors.text_muted, None),
    };
    let (x, y) = STAR_POSITIONS[index];
    let meta = star_meta(project, kind == StarKind::Lit);
    let elevated = moon.surface_elevated;
    let shadows = moon_elevated_shadows(MoonElevationLevel::E2, cx);
    let hover_shadows = shadows.clone();

    // A zero-height row centred on the star's y, so the dot sits on the line's end whatever the
    // label's height.
    h_flex()
        .absolute()
        .left(relative(x / SKY_DESIGN_WIDTH))
        .top(px(y))
        .h(px(0.))
        .items_center()
        .child(
            h_flex()
                .id(("home-star", index))
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{}, {meta}", project.name)))
                .flex_none()
                .ml(px(-(STAR_PADDING_LEFT + dot_size / 2.0)))
                .gap(px(10.))
                .items_center()
                .pl(px(STAR_PADDING_LEFT))
                .pr(px(10.))
                .py(px(6.))
                .rounded(px(10.))
                .cursor_pointer()
                .when(kind == StarKind::Lit, |this| {
                    this.bg(elevated).shadow(shadows)
                })
                .hover(move |style| style.bg(elevated).shadow(hover_shadows))
                .child(
                    div()
                        .flex_none()
                        .size(px(dot_size))
                        .rounded_full()
                        .bg(dot_color)
                        .when_some(dot_ring, |this, color| this.shadow(ring(color))),
                )
                .child(
                    v_flex()
                        .whitespace_nowrap()
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.text)
                                .child(project.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(colors.text_placeholder)
                                .child(meta),
                        ),
                )
                .on_click(emit(&scene.on_event, HomeEvent::Open(index))),
        )
}

fn constellation(scene: &HomeScene, cx: &App) -> impl IntoElement {
    let count = scene.projects.len().min(MAX_STARS);
    sky_box()
        .role(Role::List)
        .aria_label("Recent projects")
        .bg(sky_background(cx))
        .child(constellation_lines(
            count,
            cx.theme().colors().border_selected,
        ))
        .children(
            scene
                .projects
                .iter()
                .take(MAX_STARS)
                .enumerate()
                .map(|(index, project)| star(scene, index, project, cx)),
        )
}

fn empty_sky(scene: &HomeScene, cx: &App) -> impl IntoElement {
    let subtitle = inline_flow(
        std::iter::once(Inline::Text("Open a folder to place your first star."))
            .chain(scene.open_folder_shortcut.clone().map(Inline::Key))
            .collect(),
    );
    sky_box().bg(sky_background(cx)).child(
        EmptyState::new("An empty sky")
            .illustration(EmptyStateIllustration::Horizon)
            .subtitle_element(subtitle),
    )
}

fn actions(scene: &HomeScene) -> impl IntoElement {
    let handler = &scene.on_event;
    let selected = scene.projects.get(scene.selected);
    h_flex()
        .gap(px(8.))
        .items_center()
        .when_some(selected, |this, project| {
            this.child(
                Button::new("home-reopen", format!("Reopen {}", project.name))
                    .style(ButtonStyle::PrimaryHuman)
                    .on_click(emit(handler, HomeEvent::Open(scene.selected))),
            )
        })
        .child(
            ButtonLike::new("home-open-folder")
                .style(ButtonStyle::Secondary)
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(Label::new("Open folder").color(Color::Default))
                        .when_some(scene.open_folder_shortcut.clone(), |this, keys| {
                            this.child(Kbd::new(keys))
                        }),
                )
                .on_click(emit(handler, HomeEvent::OpenFolder)),
        )
        .child(
            Button::new("home-clone-repository", "Clone repository")
                .style(ButtonStyle::Subtle)
                .color(Color::Muted)
                .on_click(emit(handler, HomeEvent::CloneRepository)),
        )
        .child(
            Button::new("home-new-file", "New file")
                .style(ButtonStyle::Subtle)
                .color(Color::Muted)
                .on_click(emit(handler, HomeEvent::NewFile)),
        )
}

fn section_heading(text: &'static str, cx: &App) -> gpui::Div {
    div()
        .flex_none()
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().colors().text_placeholder)
        .child(text)
}

fn list_row(id: impl Into<gpui::ElementId>, cx: &App) -> gpui::Stateful<gpui::Div> {
    let hover = cx.theme().colors().ghost_element_hover;
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(6.))
        .items_center()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(cx.theme().colors().text)
        .hover(move |style| style.bg(hover))
}

fn trailing(text: String, color: Hsla) -> impl IntoElement {
    div()
        .ml_auto()
        .flex_none()
        .text_size(px(11.))
        .line_height(px(16.))
        .text_color(color)
        .child(text)
}

fn recent_list(scene: &HomeScene, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let rows = VISIBLE_RECENT_ROWS as f32;
    v_flex()
        .id("home-recent")
        .role(Role::List)
        .aria_label("Recent projects")
        .flex_none()
        .gap(px(COLUMN_GAP))
        .max_h(px(rows * LIST_ROW_HEIGHT + (rows - 1.0) * COLUMN_GAP))
        .overflow_y_scroll()
        .children(scene.projects.iter().enumerate().map(|(index, project)| {
            // The lit star already shows the selection; past the stars only the list can.
            let highlighted = index == scene.selected && index >= MAX_STARS;
            let time = short_relative_time(project.opened_ago);
            list_row(("home-recent", index), cx)
                .role(Role::ListItem)
                .when(highlighted, |this| this.bg(colors.ghost_element_hover))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(project.name.clone()),
                )
                .child(trailing(
                    if project.pending_review > 0 {
                        format!("◐ {} · {time}", project.pending_review)
                    } else {
                        time
                    },
                    colors.text_placeholder,
                ))
                .on_click(emit(&scene.on_event, HomeEvent::Open(index)))
        }))
}

fn agent_rows(scene: &HomeScene, cx: &App) -> Vec<AnyElement> {
    scene
        .agents
        .iter()
        .map(|agent| {
            list_row(SharedString::from(format!("home-agent-{}", agent.id)), cx)
                // A state with an orbit path draws 4px around the disc; a fixed slot keeps the
                // names lined up and the row height steady.
                .child(
                    h_flex().size(px(20.)).flex_none().justify_center().child(
                        AgentAvatar::new(agent.id.clone(), agent.name.clone())
                            .size(AgentAvatarSize::List20)
                            .state(agent.status.avatar_state())
                            .provider_icon(agent.icon),
                    ),
                )
                .child(agent.name.clone())
                .child(trailing(
                    agent.status.label().to_string(),
                    agent.status.color(cx),
                ))
                .into_any_element()
        })
        .collect()
}

fn tip(scene: &HomeScene, cx: &App) -> impl IntoElement {
    let mut parts = vec![Inline::Text(
        "Constellation is a view of the same list. Press",
    )];
    if let Some(keys) = scene.home_shortcut.clone() {
        parts.push(Inline::Key(keys));
    }
    parts.push(Inline::Text("for Home,"));
    parts.push(Inline::Key("↑↓".into()));
    parts.push(Inline::Text("to move between stars."));
    v_flex()
        .mt_auto()
        .flex_none()
        .gap(px(6.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(cx.theme().moon().surface_elevated)
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(cx.theme().colors().text_muted)
        .child(inline_flow(parts))
        .child(
            div().child(
                Button::new(
                    "home-import-settings",
                    "Import settings from VS Code or Cursor",
                )
                .style(ButtonStyle::Transparent)
                .label_size(LabelSize::Small)
                .color(Color::Muted)
                .on_click(emit(&scene.on_event, HomeEvent::ImportSettings)),
            ),
        )
}

impl RenderOnce for HomeScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let selected = self.projects.get(self.selected);
        let header = v_flex()
            .flex_none()
            .child(title(cx))
            .when_some(selected, |this, project| {
                this.child(subtitle(project, &self.agents, cx))
            });
        let sky = if self.projects.is_empty() {
            empty_sky(&self, cx).into_any_element()
        } else {
            constellation(&self, cx).into_any_element()
        };

        h_flex()
            .size_full()
            .items_start()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(64.))
                    .py(px(56.))
                    .gap(px(28.))
                    .child(header)
                    .child(sky)
                    .child(actions(&self)),
            )
            .child(
                v_flex()
                    .flex_none()
                    .w(px(RIGHT_COLUMN_WIDTH))
                    .h_full()
                    .px(px(28.))
                    .py(px(40.))
                    .gap(px(COLUMN_GAP))
                    .bg(cx.theme().moon().surface_panel)
                    .when(!self.projects.is_empty(), |this| {
                        this.child(section_heading("RECENT", cx))
                            .child(recent_list(&self, cx))
                    })
                    .when(!self.agents.is_empty(), |this| {
                        this.child(section_heading("AGENTS", cx).mt(px(12.)))
                            .children(agent_rows(&self, cx))
                    })
                    .child(tip(&self, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60;
    const DAY: u64 = 24 * 60 * MINUTE;

    fn ago(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn relative_times_match_the_card() {
        assert_eq!(relative_time(ago(12 * MINUTE)), "12 min ago");
        assert_eq!(relative_time(ago(DAY)), "yesterday");
        assert_eq!(relative_time(ago(2 * DAY)), "2 days ago");
        assert_eq!(relative_time(ago(7 * DAY)), "last week");
        assert_eq!(relative_time(ago(21 * DAY)), "3 weeks ago");
        assert_eq!(relative_time(ago(5)), "just now");
        assert_eq!(relative_time(ago(3 * 60 * MINUTE)), "3 hours ago");
        assert_eq!(relative_time(ago(400 * DAY)), "last year");
    }

    #[test]
    fn short_relative_times_match_the_card() {
        assert_eq!(short_relative_time(ago(12 * MINUTE)), "12m");
        assert_eq!(short_relative_time(ago(DAY)), "1d");
        assert_eq!(short_relative_time(ago(2 * DAY)), "2d");
        assert_eq!(short_relative_time(ago(7 * DAY)), "1w");
        assert_eq!(short_relative_time(ago(21 * DAY)), "3w");
        assert_eq!(short_relative_time(ago(2 * 60 * MINUTE)), "2h");
    }

    #[test]
    fn lit_star_meta_carries_branch_and_review() {
        let project = HomeProject {
            name: "moon-core".into(),
            branch: Some("main".into()),
            opened_ago: ago(12 * MINUTE),
            pending_review: 2,
        };
        assert_eq!(
            star_meta(&project, true),
            "main · 12 min ago · ◐ 2 to review"
        );
        assert_eq!(star_meta(&project, false), "12 min ago");
        let quiet = HomeProject {
            branch: None,
            pending_review: 0,
            ..project
        };
        assert_eq!(star_meta(&quiet, true), "12 min ago");
    }

    #[test]
    fn stars_fade_with_age_and_the_selection_is_lit() {
        assert_eq!(star_kind(0, 0), StarKind::Lit);
        assert_eq!(star_kind(1, 0), StarKind::Bright);
        assert_eq!(star_kind(2, 0), StarKind::Bright);
        assert_eq!(star_kind(3, 0), StarKind::Faint);
        assert_eq!(star_kind(0, 3), StarKind::Bright);
        assert_eq!(star_kind(3, 3), StarKind::Lit);
    }

    #[test]
    fn star_positions_are_spread_out_and_inside_the_sky() {
        for (index, (x, y)) in STAR_POSITIONS.iter().enumerate() {
            assert!((0.0..SKY_DESIGN_WIDTH).contains(x), "star {index} x");
            assert!((0.0..SKY_HEIGHT).contains(y), "star {index} y");
            for (other, (other_x, other_y)) in STAR_POSITIONS.iter().enumerate().skip(index + 1) {
                let close = (x - other_x).abs() < 120.0 && (y - other_y).abs() < 36.0;
                assert!(!close, "stars {index} and {other} overlap");
            }
        }
        for (index, parent) in STAR_PARENTS.iter().enumerate().skip(1) {
            assert!(*parent < index, "star {index} links to a later star");
        }
    }

    #[test]
    fn idle_agents_count_only_ready_agents() {
        let agent = |status| HomeAgent {
            id: "codex".into(),
            name: "Codex".into(),
            icon: IconName::AgentCodex,
            status,
        };
        assert_eq!(idle_agents_line(&[]), "no agents idle");
        assert_eq!(
            idle_agents_line(&[agent(AgentStatus::Ready), agent(AgentStatus::SignIn)]),
            "1 agent idle"
        );
        assert_eq!(
            idle_agents_line(&[agent(AgentStatus::Ready), agent(AgentStatus::Ready)]),
            "2 agents idle"
        );
    }
}
