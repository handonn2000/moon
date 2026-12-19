// Allow blocking process commands in this binary - it's a synchronous test runner
#![allow(clippy::disallowed_methods)]

//! Visual Test Runner
//!
//! This binary runs visual regression tests for Zed's UI. It captures screenshots
//! of real Zed windows and compares them against baseline images.
//!
//! **Note: This tool is macOS-only** because it uses `VisualTestAppContext` which
//! depends on the macOS Metal renderer for accurate screenshot capture.
//!
//! ## How It Works
//!
//! This tool uses `VisualTestAppContext` which combines:
//! - Real Metal/compositor rendering for accurate screenshots
//! - Deterministic task scheduling via TestDispatcher
//! - Controllable time via `advance_clock` for testing time-based behaviors
//!
//! This approach:
//! - Does NOT require Screen Recording permission
//! - Does NOT require the window to be visible on screen
//! - Captures raw GPUI output without system window chrome
//! - Is fully deterministic - tooltips, animations, etc. work reliably
//!
//! ## Usage
//!
//! Run the visual tests:
//!   cargo run -p moon --bin moon_visual_test_runner --features visual-tests
//!
//! Update baseline images (when UI intentionally changes):
//!   UPDATE_BASELINES=1 cargo run -p moon --bin moon_visual_test_runner --features visual-tests
//!
//! Run only one design card (see `visual_cards`), or `make visual CARD=<Name>`:
//!   cargo run -p moon --bin moon_visual_test_runner --features visual-tests -- --card Button
//!
//! ## Environment Variables
//!
//!   UPDATE_BASELINES (or UPDATE_BASELINE) - Set to update baseline images instead of comparing
//!   VISUAL_CARD - Run only the named card; `--card <Name>` takes precedence
//!   VISUAL_TEST_OUTPUT_DIR - Directory to save test output (default: target/visual_tests)
//!
//! ## Adding a card
//!
//! Each design card is a `VisualCard` in `VISUAL_CARDS`; each of its cells is a `VisualCell`
//! with an id, a window size and a render function. Every cell is captured in the nocturne,
//! daymoon and eclipse themes and compared against
//! `apps/desktop/test_fixtures/visual_tests/<Card>/<cell>-<theme>.png`; a cell fails when more
//! than `visual_cards::MAX_DIFF_RATIO` (1%) of its pixels differ.
//!
//! 1. Add a `VisualCard { name: "Splash", full_bleed, reduce_motion, cells: &[...] }` entry with a
//!    render function per cell.
//! 2. Create its goldens: `UPDATE_BASELINES=1 make visual CARD=Splash`.
//! 3. Review the new PNGs, commit them, then check with `make visual CARD=Splash`.

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod visual_cards;

// Stub main for non-macOS platforms
#[cfg(not(target_os = "macos"))]
fn main() {
    if let Err(error) = selected_cards_from_environment() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    eprintln!("Visual test runner is only supported on macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    // Set ZED_STATELESS early to prevent file system access to real config directories
    // This must be done before any code accesses moon_env_vars::ZED_STATELESS
    // SAFETY: We're at the start of main(), before any threads are spawned
    unsafe {
        std::env::set_var("ZED_STATELESS", "1");
    }

    env_logger::builder()
        .filter_level(log::LevelFilter::Info)
        .init();

    let update_baseline = should_update_baselines();
    let card_selection = match selected_cards_from_environment() {
        Ok(card_selection) => card_selection,
        Err(error) => {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
    };

    // Create a temporary directory for test files
    // Canonicalize the path to resolve symlinks (on macOS, /var -> /private/var)
    // which prevents "path does not exist" errors during worktree scanning
    // Use keep() to prevent auto-cleanup - background worktree tasks may still be running
    // when tests complete, so we let the OS clean up temp directories on process exit
    let temp_dir = tempfile::tempdir().expect("Failed to create temp directory");
    let temp_path = temp_dir.keep();
    let canonical_temp = temp_path
        .canonicalize()
        .expect("Failed to canonicalize temp directory");
    let project_path = canonical_temp.join("project");
    std::fs::create_dir_all(&project_path).expect("Failed to create project directory");

    // Create test files in the real filesystem
    create_test_files(&project_path);

    let test_result = std::panic::catch_unwind(|| {
        run_visual_tests(project_path, update_baseline, card_selection)
    });

    // Note: We don't delete temp_path here because background worktree tasks may still
    // be running. The directory will be cleaned up when the process exits or by the OS.

    match test_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            eprintln!("Visual tests failed: {}", e);
            std::process::exit(1);
        }
        Err(_) => {
            eprintln!("Visual tests panicked");
            std::process::exit(1);
        }
    }
}

// All macOS-specific imports grouped together
#[cfg(target_os = "macos")]
use {
    anyhow::{Context as _, Result},
    assets::Assets,
    gpui::{
        App, AppContext as _, Bounds, KeyBinding, Modifiers, UpdateGlobal as _,
        VisualTestAppContext, WindowBounds, WindowHandle, WindowOptions, point, px, size,
    },
    moon_actions::OpenSettingsAt,
    project_panel::ProjectPanel,
    settings::{SettingsStore, ThemeName, ThemeSelection},
    settings_ui::SettingsWindow,
    std::{
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    },
    util::ResultExt as _,
    workspace::{AppState, MultiWorkspace, Workspace},
};

// All macOS-specific constants grouped together
#[cfg(target_os = "macos")]
mod constants {
    use std::time::Duration;

    /// Baseline images are stored relative to this file
    pub const BASELINE_DIR: &str = "apps/desktop/test_fixtures/visual_tests";

    /// Tooltip show delay - must match TOOLTIP_SHOW_DELAY in gpui/src/elements/div.rs
    pub const TOOLTIP_SHOW_DELAY: Duration = Duration::from_millis(500);
}

#[cfg(target_os = "macos")]
use constants::*;

type CellRender = fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyElement;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct VisualCard {
    name: &'static str,
    /// Cells fill the window edge to edge instead of sitting in the 16px card padding,
    /// for surfaces that are a whole window, like the splash.
    full_bleed: bool,
    /// Renders with Reduce Motion on, so loaders without a phase hook (the splash phase
    /// line's `PhaseLoader`) draw their static frame instead of a wall-clock one.
    reduce_motion: bool,
    cells: &'static [VisualCell],
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct VisualCell {
    id: &'static str,
    width: f32,
    height: f32,
    render: CellRender,
}

static VISUAL_CARDS: &[VisualCard] = &[
    VisualCard {
        name: "PhaseLoader",
        full_bleed: false,
        reduce_motion: false,
        cells: &[
            VisualCell {
                id: "indeterminate",
                width: 240.0,
                height: 64.0,
                render: render_phase_loader_indeterminate,
            },
            VisualCell {
                id: "determinate",
                width: 240.0,
                height: 64.0,
                render: render_phase_loader_determinate,
            },
        ],
    },
    VisualCard {
        name: "Button",
        full_bleed: false,
        reduce_motion: false,
        cells: &[
            VisualCell {
                id: "styles",
                width: 640.0,
                height: 64.0,
                render: render_button_styles,
            },
            VisualCell {
                id: "disabled",
                width: 640.0,
                height: 64.0,
                render: render_button_disabled,
            },
        ],
    },
    VisualCard {
        name: "Dialog",
        full_bleed: false,
        reduce_motion: false,
        cells: &[
            VisualCell {
                id: "eclipse-confirm",
                width: 480.0,
                height: 320.0,
                render: render_dialog_eclipse_confirm,
            },
            VisualCell {
                id: "unsaved-confirm",
                width: 480.0,
                height: 240.0,
                render: render_dialog_unsaved_confirm,
            },
        ],
    },
    VisualCard {
        name: "Toast",
        full_bleed: false,
        reduce_motion: false,
        cells: &[VisualCell {
            id: "announcement",
            width: 400.0,
            height: 240.0,
            render: render_toast_announcement,
        }],
    },
    VisualCard {
        name: "Splash",
        full_bleed: true,
        reduce_motion: true,
        cells: &[
            VisualCell {
                id: "moonrise-600ms",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_moonrise_600ms,
            },
            VisualCell {
                id: "settled-1300ms",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_settled_1300ms,
            },
            VisualCell {
                id: "settled",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_settled,
            },
        ],
    },
    VisualCard {
        name: "SplashStates",
        full_bleed: true,
        reduce_motion: true,
        cells: &[
            VisualCell {
                id: "slow",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_slow,
            },
            VisualCell {
                id: "very-slow",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_very_slow,
            },
            VisualCell {
                id: "stalled",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_stalled,
            },
            VisualCell {
                id: "error",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_error,
            },
            VisualCell {
                id: "warm",
                width: SPLASH_CELL_WIDTH,
                height: SPLASH_CELL_HEIGHT,
                render: render_splash_warm,
            },
        ],
    },
    VisualCard {
        name: "Onboarding",
        full_bleed: true,
        reduce_motion: true,
        cells: &[VisualCell {
            id: "agents",
            width: ONBOARDING_CELL_WIDTH,
            height: ONBOARDING_CELL_HEIGHT,
            render: render_onboarding_agents,
        }],
    },
    VisualCard {
        name: "OnboardingFlow",
        full_bleed: true,
        reduce_motion: true,
        cells: &[
            VisualCell {
                id: "welcome",
                width: ONBOARDING_CELL_WIDTH,
                height: ONBOARDING_CELL_HEIGHT,
                render: render_onboarding_welcome,
            },
            VisualCell {
                id: "theme",
                width: ONBOARDING_CELL_WIDTH,
                height: ONBOARDING_CELL_HEIGHT,
                render: render_onboarding_theme,
            },
            VisualCell {
                id: "keymap",
                width: ONBOARDING_CELL_WIDTH,
                height: ONBOARDING_CELL_HEIGHT,
                render: render_onboarding_keymap,
            },
            VisualCell {
                id: "first-light",
                width: ONBOARDING_CELL_WIDTH,
                height: ONBOARDING_CELL_HEIGHT,
                render: render_onboarding_first_light,
            },
        ],
    },
    VisualCard {
        name: "Home",
        full_bleed: true,
        reduce_motion: true,
        cells: &[
            VisualCell {
                id: "default",
                width: HOME_CELL_WIDTH,
                height: HOME_CELL_HEIGHT,
                render: render_home_default,
            },
            VisualCell {
                id: "empty",
                width: HOME_CELL_WIDTH,
                height: HOME_CELL_HEIGHT,
                render: render_home_empty,
            },
        ],
    },
    VisualCard {
        name: "EmptyState",
        full_bleed: false,
        reduce_motion: true,
        cells: &[
            VisualCell {
                id: "search-idle",
                width: EMPTY_STATE_CELL_WIDTH,
                height: EMPTY_STATE_CELL_HEIGHT,
                render: render_empty_state_search_idle,
            },
            VisualCell {
                id: "git-clean",
                width: EMPTY_STATE_CELL_WIDTH,
                height: EMPTY_STATE_CELL_HEIGHT,
                render: render_empty_state_git_clean,
            },
        ],
    },
];

/// The Home card frame (1200×620).
const HOME_CELL_WIDTH: f32 = 1200.0;
const HOME_CELL_HEIGHT: f32 = 620.0;

/// One EmptyState card block (420×260) plus the 16px card padding on each side.
const EMPTY_STATE_CELL_WIDTH: f32 = 452.0;
const EMPTY_STATE_CELL_HEIGHT: f32 = 292.0;

/// The splash window size from `moon_splash`.
const SPLASH_CELL_WIDTH: f32 = 560.0;
const SPLASH_CELL_HEIGHT: f32 = 360.0;

/// The onboarding card frame (1200×680 in the Onboarding and OnboardingFlow cards).
const ONBOARDING_CELL_WIDTH: f32 = 1200.0;
const ONBOARDING_CELL_HEIGHT: f32 = 680.0;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct CardSelection {
    cards: Vec<&'static VisualCard>,
    filtered: bool,
}

fn selected_cards_from_environment() -> anyhow::Result<CardSelection> {
    let requested = visual_cards::requested_card_name(
        std::env::args().skip(1),
        std::env::var("VISUAL_CARD").ok(),
    )?;
    let cards = visual_cards::select_cards(
        VISUAL_CARDS,
        |card: &VisualCard| card.name,
        requested.as_deref(),
    )?;
    Ok(CardSelection {
        cards,
        filtered: requested.is_some(),
    })
}

fn render_phase_loader_indeterminate(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{PhaseLoader, PhaseLoaderMode, PhaseLoaderVariant, prelude::*};
    h_flex()
        .gap(px(14.0))
        .items_center()
        .child(
            PhaseLoader::new("phase_loader_human")
                .size(px(16.0))
                .phase_override(0.25),
        )
        .child(
            PhaseLoader::new("phase_loader_agent")
                .size(px(16.0))
                .variant(PhaseLoaderVariant::Agent)
                .phase_override(0.70),
        )
        .child(
            PhaseLoader::new("phase_loader_error")
                .mode(PhaseLoaderMode::Error)
                .size(px(18.0)),
        )
        .into_any_element()
}

fn render_phase_loader_determinate(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{PhaseLoader, prelude::*};
    h_flex()
        .gap(px(14.0))
        .items_center()
        .child(PhaseLoader::determinate("phase_loader_empty", 0.0).size(px(18.0)))
        .child(PhaseLoader::determinate("phase_loader_half", 0.5).size(px(18.0)))
        .child(PhaseLoader::determinate("phase_loader_full", 1.0).size(px(18.0)))
        .into_any_element()
}

fn button_row(disabled: bool) -> gpui::AnyElement {
    use ui::prelude::*;
    h_flex()
        .gap(px(8.0))
        .items_center()
        .children(
            [
                ("button_human", "Allow once", ButtonStyle::PrimaryHuman),
                ("button_agent", "Ask Claude", ButtonStyle::PrimaryAgent),
                ("button_secondary", "Cancel", ButtonStyle::Secondary),
                ("button_danger", "Discard", ButtonStyle::Danger),
                (
                    "button_danger_solid",
                    "Discard 7 files",
                    ButtonStyle::DangerSolid,
                ),
            ]
            .into_iter()
            .map(|(id, label, style)| {
                Button::new(id, label)
                    .style(style)
                    .size(ButtonSize::Medium)
                    .disabled(disabled)
            }),
        )
        .into_any_element()
}

fn render_button_styles(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    button_row(false)
}

fn render_button_disabled(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    button_row(true)
}

fn render_dialog_eclipse_confirm(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{MoonDialog, prelude::*};
    MoonDialog::eclipse_confirm(
        "eclipse_dialog",
        "Discard all changes in 3 files?",
        "Discard 3 files",
        |_, _, _| {},
        |_, _, _| {},
    )
    .body("This can't be undone.")
    .affected_items([
        "crates/ui/src/components/modal.rs",
        "crates/ui/src/components/button/button.rs",
        "crates/ui/src/components/progress/phase_loader.rs",
    ])
    .into_any_element()
}

fn render_dialog_unsaved_confirm(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{MoonDialog, prelude::*};
    MoonDialog::unsaved_confirm(
        "unsaved_dialog",
        "main.rs",
        |_, _, _| {},
        |_, _, _| {},
        |_, _, _| {},
    )
    .into_any_element()
}

fn render_toast_announcement(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use ui::{AnnouncementToast, prelude::*};
    div()
        .w_80()
        .child(
            AnnouncementToast::new()
                .heading("What's new in Moon")
                .description("Phase loaders now follow the moon cycle."),
        )
        .into_any_element()
}

fn splash_scene(
    presentation: moon_splash::Presentation,
    since_show: std::time::Duration,
) -> moon_splash::SplashScene {
    moon_splash::SplashScene {
        presentation,
        since_show,
        version: Some("v0.2.0".into()),
        ..moon_splash::SplashScene::settled()
    }
}

/// A phase line that has finished fading in, so its opacity does not depend on timing.
fn settled_phase(
    phase: moon_splash::SplashPhase,
) -> Option<(moon_splash::SplashPhase, std::time::Duration)> {
    Some((phase, moon_splash::PHASE_FADE))
}

fn slow_extensions_scene() -> moon_splash::SplashScene {
    moon_splash::SplashScene {
        phase: settled_phase(moon_splash::SplashPhase::LoadingExtensions {
            loaded: 21,
            total: 38,
        }),
        ..splash_scene(
            moon_splash::Presentation::Abbreviated,
            std::time::Duration::ZERO,
        )
    }
}

/// First visible Moonrise frame: the splash window appears 600ms into startup.
fn render_splash_moonrise_600ms(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    splash_scene(
        moon_splash::Presentation::Moonrise,
        std::time::Duration::ZERO,
    )
    .into_any_element()
}

/// 1.3s into startup (700ms after show), mid Moonrise, with the phase line shown.
fn render_splash_settled_1300ms(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    moon_splash::SplashScene {
        phase: settled_phase(moon_splash::SplashPhase::Waking),
        ..splash_scene(
            moon_splash::Presentation::Moonrise,
            std::time::Duration::from_millis(700),
        )
    }
    .into_any_element()
}

fn onboarding_agents_fixture() -> onboarding::agents_step::AgentsStep {
    use agent_spi::ProviderAvailability;
    use onboarding::agents_step::{AgentsStep, ProviderCard, provider_icon};
    let ready = |version: &str| ProviderAvailability::Ready {
        version: Some(version.to_string()),
        account_masked: None,
    };
    let card = |id: &str, name: &str, availability: ProviderAvailability| ProviderCard {
        id: id.to_string(),
        name: name.to_string().into(),
        icon: provider_icon(id),
        availability,
    };
    AgentsStep {
        providers: vec![
            card("claude-code", "Claude Code", ready("claude 2.1")),
            card("codex", "Codex", ready("codex 0.48")),
            card(
                "antigravity",
                "Antigravity",
                ProviderAvailability::NeedsAuth {
                    login_command: Some("agy login".to_string()),
                },
            ),
            card(
                "opencode",
                "OpenCode",
                ProviderAvailability::NotInstalled {
                    install_command: None,
                    guide_url: None,
                },
            ),
            card("dsh-native", "DeepSeek (built in)", ready("built in")),
            card("grok", "Grok", ready("grok 0.9")),
        ],
        deepseek_saved: true,
        ..AgentsStep::default()
    }
}

fn onboarding_scene(step: onboarding::OnboardingStep) -> onboarding::scene::OnboardingScene {
    onboarding::scene::OnboardingScene {
        agents: onboarding_agents_fixture(),
        ..onboarding::scene::OnboardingScene::new(step)
    }
}

fn render_onboarding_agents(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    onboarding_scene(onboarding::OnboardingStep::Agents).into_any_element()
}

fn render_onboarding_welcome(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    onboarding_scene(onboarding::OnboardingStep::Welcome).into_any_element()
}

fn render_onboarding_theme(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    onboarding_scene(onboarding::OnboardingStep::Theme).into_any_element()
}

fn render_onboarding_keymap(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    use onboarding::keymap_step::{DetectedEditor, KeymapStep};
    let editor = |id: &str, name: &str, detail: &str, icon, base_keymap| DetectedEditor {
        id: id.to_string(),
        name: name.to_string().into(),
        detail: detail.to_string().into(),
        icon,
        base_keymap,
    };
    onboarding::scene::OnboardingScene {
        keymap: KeymapStep {
            editors: vec![
                editor(
                    "vscode",
                    "VS Code",
                    "42 settings · 12 keybindings · 9 extensions",
                    ui::IconName::EditorVsCode,
                    "VSCode",
                ),
                editor(
                    "zed",
                    "Zed",
                    "settings.json · keymap.json",
                    ui::IconName::Keyboard,
                    "Moon",
                ),
            ],
            import_from: Some("vscode".to_string()),
            base_keymap: "VSCode".to_string(),
            ..KeymapStep::default()
        },
        ..onboarding_scene(onboarding::OnboardingStep::Keymap)
    }
    .into_any_element()
}

fn render_onboarding_first_light(
    _window: &mut gpui::Window,
    _cx: &mut gpui::App,
) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    onboarding::scene::OnboardingScene {
        first_light: onboarding::scene::FirstLight {
            summary: vec![
                "Nocturne".into(),
                "VS Code keymap".into(),
                "4 agents ready".into(),
            ],
            sample_available: false,
        },
        ..onboarding_scene(onboarding::OnboardingStep::FirstLight)
    }
    .into_any_element()
}

fn home_scene(projects: Vec<plugin_home::scene::HomeProject>) -> plugin_home::scene::HomeScene {
    use plugin_home::scene::{AgentStatus, HomeAgent, HomeScene};
    let agent = |id: &'static str, status| HomeAgent {
        id: id.into(),
        name: plugin_home::provider_label(id).to_string().into(),
        icon: plugin_home::provider_icon(id),
        status,
    };
    HomeScene {
        open_folder_shortcut: Some("⌘O".into()),
        home_shortcut: Some("⌥⌘O".into()),
        ..HomeScene::new(
            projects,
            vec![
                agent("claude-code", AgentStatus::Ready),
                agent("codex", AgentStatus::Ready),
                agent("antigravity", AgentStatus::SignIn),
                agent("grok", AgentStatus::Ready),
            ],
        )
    }
}

fn render_home_default(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    use plugin_home::scene::HomeProject;
    use std::time::Duration;
    const DAY: u64 = 24 * 60 * 60;
    let project =
        |name: &'static str, branch: Option<&'static str>, ago: u64, review| HomeProject {
            name: name.into(),
            branch: branch.map(Into::into),
            opened_ago: Duration::from_secs(ago),
            pending_review: review,
        };
    home_scene(vec![
        project("moon-core", Some("main"), 12 * 60, 2),
        project("gpui-sandbox", Some("main"), DAY, 0),
        project("tide-server", None, 2 * DAY, 0),
        project("dotfiles", None, 7 * DAY, 0),
        project("moon.dev", None, 21 * DAY, 0),
    ])
    .into_any_element()
}

fn render_home_empty(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    home_scene(Vec::new()).into_any_element()
}

fn empty_state_block(state: ui::EmptyState, cx: &gpui::App) -> gpui::AnyElement {
    use ui::prelude::*;
    div()
        .w(px(420.0))
        .h(px(260.0))
        .rounded(px(10.0))
        .bg(cx.theme().moon().surface_panel)
        .child(state)
        .into_any_element()
}

fn render_empty_state_search_idle(
    _window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{EmptyState, EmptyStateIllustration, Kbd, prelude::*};
    empty_state_block(
        EmptyState::new("A clear sky.")
            .illustration(EmptyStateIllustration::Horizon)
            .subtitle_element(
                h_flex()
                    .gap(px(4.0))
                    .items_center()
                    .child("Type to search 1,204 files ·")
                    .child(Kbd::new("⌘⇧F")),
            ),
        cx,
    )
}

fn render_empty_state_git_clean(
    _window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> gpui::AnyElement {
    use ui::{EmptyState, EmptyStateIllustration, prelude::*};
    empty_state_block(
        EmptyState::new("Still waters.")
            .illustration(EmptyStateIllustration::Waves)
            .subtitle_element(
                h_flex()
                    .child("No changes since last commit on ")
                    .child(
                        div()
                            .font_family(SharedString::new_static("Geist Mono"))
                            .child("main"),
                    )
                    .child("."),
            )
            .action(
                Button::new("empty_state_view_history", "View history")
                    .style(ButtonStyle::Subtle)
                    .color(Color::Muted),
            ),
        cx,
    )
}

fn render_splash_settled(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    splash_scene(
        moon_splash::Presentation::Abbreviated,
        std::time::Duration::ZERO,
    )
    .into_any_element()
}

fn render_splash_slow(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    slow_extensions_scene().into_any_element()
}

fn render_splash_very_slow(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    moon_splash::SplashScene {
        slow_start: moon_splash::SlowStart::OfferEscape,
        ..slow_extensions_scene()
    }
    .into_any_element()
}

fn render_splash_stalled(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    moon_splash::SplashScene {
        slow_start: moon_splash::SlowStart::Stalled,
        ..slow_extensions_scene()
    }
    .into_any_element()
}

fn render_splash_error(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    moon_splash::SplashScene {
        failure: Some("An extension failed to load: html (timeout).".into()),
        ..splash_scene(
            moon_splash::Presentation::Abbreviated,
            std::time::Duration::ZERO,
        )
    }
    .into_any_element()
}

fn render_splash_warm(_window: &mut gpui::Window, _cx: &mut gpui::App) -> gpui::AnyElement {
    use gpui::IntoElement as _;
    moon_splash::SplashScene {
        phase: settled_phase(moon_splash::SplashPhase::RestoringSession),
        ..splash_scene(
            moon_splash::Presentation::Abbreviated,
            std::time::Duration::ZERO,
        )
    }
    .into_any_element()
}

#[cfg(target_os = "macos")]
const CARD_THEMES: [(&str, &str); 3] = [
    ("nocturne", theme::MOON_NOCTURNE_THEME),
    ("daymoon", theme::MOON_DAYMOON_THEME),
    ("eclipse", theme::MOON_ECLIPSE_THEME),
];

#[cfg(target_os = "macos")]
fn should_update_baselines() -> bool {
    visual_cards::update_baselines_requested(|variable| std::env::var_os(variable))
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct TestCounts {
    passed: usize,
    updated: usize,
    failed: usize,
}

#[cfg(target_os = "macos")]
impl TestCounts {
    fn record(&mut self, test_name: &str, result: Result<TestResult>) {
        match result {
            Ok(TestResult::Passed) => {
                println!("✓ {test_name}: PASSED");
                self.passed += 1;
            }
            Ok(TestResult::BaselineUpdated(_)) => {
                println!("✓ {test_name}: Baseline updated");
                self.updated += 1;
            }
            Err(error) => {
                eprintln!("✗ {test_name}: FAILED - {error:#}");
                self.failed += 1;
            }
        }
    }

    fn into_summary(self) -> Result<()> {
        println!("\n=== Test Summary ===");
        println!("Passed: {}", self.passed);
        println!("Failed: {}", self.failed);
        if self.updated > 0 {
            println!("Baselines Updated: {}", self.updated);
        }
        if self.failed > 0 {
            eprintln!("\n=== Visual Tests FAILED ===");
            Err(anyhow::anyhow!("{} tests failed", self.failed))
        } else {
            println!("\n=== All Visual Tests PASSED ===");
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
fn run_card_visual_tests(
    cards: &[&'static VisualCard],
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> TestCounts {
    let mut counts = TestCounts::default();
    let themes_loaded = cx.update(|cx| {
        theme_settings::load_user_theme(
            &theme::ThemeRegistry::global(cx),
            include_bytes!("../../../assets/themes/moon/moon.json"),
        )
    });
    if let Err(error) = themes_loaded {
        counts.record("card themes", Err(error));
        return counts;
    }

    for card in cards {
        println!(
            "\n--- Card: {} ({} cells x {} themes) ---",
            card.name,
            card.cells.len(),
            CARD_THEMES.len()
        );
        for cell in card.cells {
            for (theme_slug, theme_name) in CARD_THEMES {
                let test_name = format!("{}/{}-{}", card.name, cell.id, theme_slug);
                let baseline_path =
                    visual_cards::golden_path(&baseline_root(), card.name, cell.id, theme_slug);
                let result = run_card_cell_visual_test(
                    &test_name,
                    &baseline_path,
                    card,
                    cell,
                    theme_name,
                    cx,
                    update_baseline,
                );
                counts.record(&test_name, result);
            }
        }
    }
    counts
}

#[cfg(target_os = "macos")]
struct CardCellView {
    render: CellRender,
    padding: f32,
}

#[cfg(target_os = "macos")]
impl gpui::Render for CardCellView {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use ui::prelude::*;
        let content = (self.render)(window, cx);
        v_flex()
            .size_full()
            .bg(cx.theme().colors().background)
            .p(px(self.padding))
            .child(content)
    }
}

#[cfg(target_os = "macos")]
fn run_card_cell_visual_test(
    test_name: &str,
    baseline_path: &Path,
    card: &VisualCard,
    cell: &VisualCell,
    theme_name: &str,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    force_static_theme(theme_name, cx)?;
    if card.reduce_motion {
        cx.update(|cx| cx.set_reduce_motion(true));
    }
    let result = capture_card_cell(test_name, baseline_path, card, cell, cx, update_baseline);
    if card.reduce_motion {
        cx.update(|cx| cx.set_reduce_motion_override(None));
    }
    result
}

#[cfg(target_os = "macos")]
fn capture_card_cell(
    test_name: &str,
    baseline_path: &Path,
    card: &VisualCard,
    cell: &VisualCell,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: size(px(cell.width), px(cell.height)),
    };
    let render = cell.render;
    let padding = if card.full_bleed { 0.0 } else { 16.0 };
    let window = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |_window, cx| cx.new(|_| CardCellView { render, padding }),
            )
        })
        .with_context(|| format!("Failed to open {test_name} window"))?;
    cx.run_until_parked();

    let result =
        run_visual_test_against(test_name, baseline_path, window.into(), cx, update_baseline);

    cx.update_window(window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    result
}

#[cfg(target_os = "macos")]
fn run_visual_tests(
    project_path: PathBuf,
    update_baseline: bool,
    card_selection: CardSelection,
) -> Result<()> {
    // Create the visual test context with deterministic task scheduling
    // Use real Assets so that SVG icons render properly
    let mut cx = VisualTestAppContext::with_asset_source(
        gpui_platform::current_platform(false),
        Arc::new(Assets),
    );

    // Load embedded fonts (Inter, JetBrains Mono, etc.) so UI renders with correct fonts
    cx.update(|cx| {
        Assets.load_fonts(cx).unwrap();
    });

    // Initialize settings store with real default settings (not test settings)
    // Test settings use Courier font, but we want the real Zed fonts for visual tests
    cx.update(|cx| {
        settings::init(cx);
    });

    // Create AppState using the test initialization
    let app_state = cx.update(|cx| init_app_state(cx));

    // Set the global app state so settings_ui and other subsystems can find it
    cx.update(|cx| {
        AppState::set_global(app_state.clone(), cx);
    });

    // Initialize all Zed subsystems
    cx.update(|cx| {
        gpui_tokio::init(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        workspace::init(app_state.clone(), cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        command_palette::init(cx);
        editor::init(cx);
        title_bar::init(cx);
        project_panel::init(cx);
        outline_panel::init(cx);
        terminal_view::init(cx);
        image_viewer::init(cx);
        search::init(cx);
        lsp_locations::init(cx);
        git_ui::init(cx);
        settings_ui::init(cx);

        // Load default keymaps so tooltips can show keybindings like "f9" for ToggleBreakpoint
        // We load a minimal set of editor keybindings needed for visual tests
        cx.bind_keys([KeyBinding::new(
            "f9",
            editor::actions::ToggleBreakpoint,
            Some("Editor"),
        )]);
    });

    // Run until all initialization tasks complete
    cx.run_until_parked();

    if card_selection.filtered {
        let counts = run_card_visual_tests(&card_selection.cards, &mut cx, update_baseline);
        return counts.into_summary();
    }

    // Open workspace window
    let window_size = size(px(1280.0), px(800.0));
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: window_size,
    };

    // Create a project for the workspace
    let project = cx.update(|cx| {
        project::Project::local(
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            None,
            project::LocalProjectFlags {
                init_worktree_trust: false,
                ..Default::default()
            },
            cx,
        )
    });

    let workspace_window: WindowHandle<Workspace> = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
                    })
                },
            )
        })
        .context("Failed to open workspace window")?;

    cx.run_until_parked();

    // Add the test project as a worktree
    let add_worktree_task = workspace_window
        .update(&mut cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                project.find_or_create_worktree(&project_path, true, cx)
            })
        })
        .context("Failed to start adding worktree")?;

    // Use block_test to wait for the worktree task
    // block_test runs both foreground and background tasks, which is needed because
    // worktree creation spawns foreground tasks via cx.spawn
    // Allow parking since filesystem operations happen outside the test dispatcher
    cx.background_executor.allow_parking();
    let worktree_result = cx.foreground_executor.block_test(add_worktree_task);
    cx.background_executor.forbid_parking();
    worktree_result.context("Failed to add worktree")?;

    cx.run_until_parked();

    // Create and add the project panel
    let (weak_workspace, async_window_cx) = workspace_window
        .update(&mut cx, |workspace, window, cx| {
            (workspace.weak_handle(), window.to_async(cx))
        })
        .context("Failed to get workspace handle")?;

    cx.background_executor.allow_parking();
    let panel = cx
        .foreground_executor
        .block_test(ProjectPanel::load(weak_workspace, async_window_cx))
        .context("Failed to load project panel")?;
    cx.background_executor.forbid_parking();

    workspace_window
        .update(&mut cx, |workspace, window, cx| {
            workspace.add_panel(panel, window, cx);
        })
        .log_err();

    cx.run_until_parked();

    // Open the project panel
    workspace_window
        .update(&mut cx, |workspace, window, cx| {
            workspace.open_panel::<ProjectPanel>(window, cx);
        })
        .log_err();

    cx.run_until_parked();

    // Open main.rs in the editor
    let open_file_task = workspace_window
        .update(&mut cx, |workspace, window, cx| {
            let worktree = workspace.project().read(cx).worktrees(cx).next();
            if let Some(worktree) = worktree {
                let worktree_id = worktree.read(cx).id();
                let rel_path: std::sync::Arc<util::rel_path::RelPath> =
                    util::rel_path::rel_path("src/main.rs").into();
                let project_path: project::ProjectPath = (worktree_id, rel_path).into();
                Some(workspace.open_path(project_path, None, true, window, cx))
            } else {
                None
            }
        })
        .log_err()
        .flatten();

    if let Some(task) = open_file_task {
        cx.background_executor.allow_parking();
        let block_result = cx.foreground_executor.block_test(task);
        cx.background_executor.forbid_parking();
        if let Ok(item) = block_result {
            workspace_window
                .update(&mut cx, |workspace, window, cx| {
                    let pane = workspace.active_pane().clone();
                    pane.update(cx, |pane, cx| {
                        if let Some(index) = pane.index_for_item(item.as_ref()) {
                            pane.activate_item(index, true, true, window, cx);
                        }
                    });
                })
                .log_err();
        }
    }

    cx.run_until_parked();

    // Request a window refresh
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.refresh();
    })
    .log_err();

    cx.run_until_parked();

    // Track test results
    let mut passed = 0;
    let mut failed = 0;
    let mut updated = 0;

    // Run Test 1: Project Panel (with project panel visible)
    println!("\n--- Test 1: project_panel ---");
    match run_visual_test(
        "project_panel",
        workspace_window.into(),
        &mut cx,
        update_baseline,
    ) {
        Ok(TestResult::Passed) => {
            println!("✓ project_panel: PASSED");
            passed += 1;
        }
        Ok(TestResult::BaselineUpdated(_)) => {
            println!("✓ project_panel: Baseline updated");
            updated += 1;
        }
        Err(e) => {
            eprintln!("✗ project_panel: FAILED - {}", e);
            failed += 1;
        }
    }

    // Run Test 2: Workspace with Editor
    println!("\n--- Test 2: workspace_with_editor ---");

    // Close project panel for this test
    workspace_window
        .update(&mut cx, |workspace, window, cx| {
            workspace.close_panel::<ProjectPanel>(window, cx);
        })
        .log_err();

    cx.run_until_parked();

    match run_visual_test(
        "workspace_with_editor",
        workspace_window.into(),
        &mut cx,
        update_baseline,
    ) {
        Ok(TestResult::Passed) => {
            println!("✓ workspace_with_editor: PASSED");
            passed += 1;
        }
        Ok(TestResult::BaselineUpdated(_)) => {
            println!("✓ workspace_with_editor: Baseline updated");
            updated += 1;
        }
        Err(e) => {
            eprintln!("✗ workspace_with_editor: FAILED - {}", e);
            failed += 1;
        }
    }

    // Run Test 4: Error wrapping visual tests
    println!("\n--- Test 4: error_message_wrapping ---");
    match run_error_wrapping_visual_tests(app_state.clone(), &mut cx, update_baseline) {
        Ok(TestResult::Passed) => {
            println!("✓ error_message_wrapping: PASSED");
            passed += 1;
        }
        Ok(TestResult::BaselineUpdated(_)) => {
            println!("✓ error_message_wrapping: Baselines updated");
            updated += 1;
        }
        Err(e) => {
            eprintln!("✗ error_message_wrapping: FAILED - {}", e);
            failed += 1;
        }
    }

    // Run Test 6: Breakpoint Hover visual tests
    println!("\n--- Test 6: breakpoint_hover (3 variants) ---");
    match run_breakpoint_hover_visual_tests(app_state.clone(), &mut cx, update_baseline) {
        Ok(TestResult::Passed) => {
            println!("✓ breakpoint_hover: PASSED");
            passed += 1;
        }
        Ok(TestResult::BaselineUpdated(_)) => {
            println!("✓ breakpoint_hover: Baselines updated");
            updated += 1;
        }
        Err(e) => {
            eprintln!("✗ breakpoint_hover: FAILED - {}", e);
            failed += 1;
        }
    }

    // Run Test 10: Settings UI sub-page auto-open visual tests
    println!("\n--- Test 10: settings_ui_subpage_auto_open (2 variants) ---");
    match run_settings_ui_subpage_visual_tests(app_state.clone(), &mut cx, update_baseline) {
        Ok(TestResult::Passed) => {
            println!("✓ settings_ui_subpage_auto_open: PASSED");
            passed += 1;
        }
        Ok(TestResult::BaselineUpdated(_)) => {
            println!("✓ settings_ui_subpage_auto_open: Baselines updated");
            updated += 1;
        }
        Err(e) => {
            eprintln!("✗ settings_ui_subpage_auto_open: FAILED - {}", e);
            failed += 1;
        }
    }

    workspace_window.update(&mut cx, |workspace, window, cx| {
        anyhow::ensure!(
            workspace.active_pane().read(cx).items().next().is_some(),
            "Theme visual tests require an open editor"
        );
        workspace.open_panel::<ProjectPanel>(window, cx);
        workspace.split_pane(
            workspace.active_pane().clone(),
            workspace::SplitDirection::Right,
            window,
            cx,
        );
        Ok::<_, anyhow::Error>(())
    })??;
    cx.update(|cx| {
        theme_settings::load_user_theme(
            &theme::ThemeRegistry::global(cx),
            include_bytes!("../../../assets/themes/moon/moon.json"),
        )
    })?;

    for (test_name, theme_name) in [
        ("moon_nocturne", theme::MOON_NOCTURNE_THEME),
        ("moon_daymoon", theme::MOON_DAYMOON_THEME),
        ("moon_eclipse", theme::MOON_ECLIPSE_THEME),
    ] {
        cx.update(|cx| {
            let selected_theme = theme::ThemeRegistry::global(cx).get(theme_name)?;
            let selected_theme = theme_settings::apply_increase_contrast(
                selected_theme,
                cx.accessibility_options().increase_contrast,
            );
            theme::GlobalTheme::update_theme(cx, selected_theme);
            cx.refresh_windows();
            Ok::<_, anyhow::Error>(())
        })?;
        cx.run_until_parked();
        cx.update(|cx| {
            anyhow::ensure!(
                theme::GlobalTheme::theme(cx).name.as_ref() == theme_name,
                "Failed to activate {theme_name}"
            );
            Ok::<_, anyhow::Error>(())
        })?;
        match run_visual_test(test_name, workspace_window.into(), &mut cx, update_baseline) {
            Ok(TestResult::Passed) => passed += 1,
            Ok(TestResult::BaselineUpdated(_)) => updated += 1,
            Err(error) => {
                eprintln!("✗ {test_name}: FAILED - {error}");
                failed += 1;
            }
        }
    }

    // Run Workspace Frame visual tests at canonical 1440x900 and 1280x800 sizes (07 §6)
    println!("\n--- Workspace Frame: 1440x900 & 1280x800 ---");
    for (test_name, frame_size) in [
        ("workspace_frame_1440x900", size(px(1440.0), px(900.0))),
        ("workspace_frame_1280x800", size(px(1280.0), px(800.0))),
    ] {
        match run_workspace_frame_visual_test(
            test_name,
            frame_size,
            &project_path,
            app_state.clone(),
            &mut cx,
            update_baseline,
        ) {
            Ok(TestResult::Passed) => {
                println!("✓ {test_name}: PASSED");
                passed += 1;
            }
            Ok(TestResult::BaselineUpdated(_)) => {
                println!("✓ {test_name}: Baseline updated");
                updated += 1;
            }
            Err(error) => {
                eprintln!("✗ {test_name}: FAILED - {error}");
                failed += 1;
            }
        }
    }

    // Clean up the main workspace's worktree to stop background scanning tasks
    // This prevents "root path could not be canonicalized" errors when main() drops temp_dir
    workspace_window
        .update(&mut cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                let worktree_ids: Vec<_> =
                    project.worktrees(cx).map(|wt| wt.read(cx).id()).collect();
                for id in worktree_ids {
                    project.remove_worktree(id, cx);
                }
            });
        })
        .log_err();

    cx.run_until_parked();

    // Close the main window
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();

    // Run Moon 05 UI components visual tests across Nocturne, Daymoon, and Eclipse.
    println!("\n--- Test 11: moon_components (3 themes) ---");
    for (test_name, theme_name) in [
        ("moon_components_nocturne", theme::MOON_NOCTURNE_THEME),
        ("moon_components_daymoon", theme::MOON_DAYMOON_THEME),
        ("moon_components_eclipse", theme::MOON_ECLIPSE_THEME),
    ] {
        match run_moon_component_visual_test(test_name, theme_name, &mut cx, update_baseline) {
            Ok(TestResult::Passed) => {
                println!("✓ {test_name}: PASSED");
                passed += 1;
            }
            Ok(TestResult::BaselineUpdated(_)) => {
                println!("✓ {test_name}: Baselines updated");
                updated += 1;
            }
            Err(error) => {
                eprintln!("✗ {test_name}: FAILED - {error}");
                failed += 1;
            }
        }
    }

    ui_text::set_locale(ui_text::Locale::Vi);
    match run_vietnamese_visual_test(
        &mut cx,
        update_baseline || std::env::var("UPDATE_VI_BASELINE").is_ok(),
    ) {
        Ok(TestResult::Passed) => passed += 1,
        Ok(TestResult::BaselineUpdated(_)) => updated += 1,
        Err(error) => {
            eprintln!("✗ moon_vietnamese: FAILED - {error}");
            failed += 1;
        }
    }
    ui_text::set_locale(ui_text::Locale::En);

    let card_counts = run_card_visual_tests(&card_selection.cards, &mut cx, update_baseline);
    passed += card_counts.passed;
    updated += card_counts.updated;
    failed += card_counts.failed;

    // Run until all cleanup tasks complete
    cx.run_until_parked();

    // Give background tasks time to finish, including scrollbar hide timers (1 second)
    for _ in 0..15 {
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    // Print summary
    println!("\n=== Test Summary ===");
    println!("Passed: {}", passed);
    println!("Failed: {}", failed);
    if updated > 0 {
        println!("Baselines Updated: {}", updated);
    }

    if failed > 0 {
        eprintln!("\n=== Visual Tests FAILED ===");
        Err(anyhow::anyhow!("{} tests failed", failed))
    } else {
        println!("\n=== All Visual Tests PASSED ===");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn force_static_theme(theme_name: &str, cx: &mut VisualTestAppContext) -> Result<()> {
    // Pin a Static theme in settings. Opening a new Workspace observes window
    // appearance and calls reload_theme; with Dynamic+System that reverts to
    // Daymoon on light CI runners even after GlobalTheme was set to Nocturne.
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.theme.theme = Some(ThemeSelection::Static(ThemeName(theme_name.into())));
            });
        });
        let selected_theme = theme::ThemeRegistry::global(cx).get(theme_name)?;
        let selected_theme = theme_settings::apply_increase_contrast(
            selected_theme,
            cx.accessibility_options().increase_contrast,
        );
        theme::GlobalTheme::update_theme(cx, selected_theme);
        cx.refresh_windows();
        Ok::<_, anyhow::Error>(())
    })?;
    cx.run_until_parked();
    cx.update(|cx| {
        anyhow::ensure!(
            theme::GlobalTheme::theme(cx).name.as_ref() == theme_name,
            "Failed to activate {theme_name}"
        );
        Ok(())
    })?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn run_workspace_frame_visual_test(
    test_name: &str,
    window_size: gpui::Size<gpui::Pixels>,
    project_path: &Path,
    app_state: Arc<AppState>,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    force_static_theme(theme::MOON_NOCTURNE_THEME, cx)?;

    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: window_size,
    };

    let project = cx.update(|cx| {
        project::Project::local(
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            None,
            project::LocalProjectFlags {
                init_worktree_trust: false,
                ..Default::default()
            },
            cx,
        )
    });

    let frame_window: WindowHandle<Workspace> = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
                    })
                },
            )
        })
        .context("Failed to open workspace frame visual test window")?;
    cx.run_until_parked();

    // Workspace::new may reload_theme from window appearance; re-assert Nocturne.
    force_static_theme(theme::MOON_NOCTURNE_THEME, cx)?;

    let add_worktree_task = frame_window
        .update(cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                project.find_or_create_worktree(project_path, true, cx)
            })
        })
        .context("Failed to start adding worktree for workspace frame visual test")?;

    cx.background_executor.allow_parking();
    let worktree_result = cx.foreground_executor.block_test(add_worktree_task);
    cx.background_executor.forbid_parking();
    worktree_result.context("Failed to add worktree for workspace frame visual test")?;
    cx.run_until_parked();

    let (weak_workspace, async_window_cx) = frame_window
        .update(cx, |workspace, window, cx| {
            (workspace.weak_handle(), window.to_async(cx))
        })
        .context("Failed to get workspace handle for workspace frame visual test")?;

    cx.background_executor.allow_parking();
    let panel = cx
        .foreground_executor
        .block_test(ProjectPanel::load(weak_workspace, async_window_cx))
        .context("Failed to load project panel for workspace frame visual test")?;
    cx.background_executor.forbid_parking();

    frame_window
        .update(cx, |workspace, window, cx| {
            workspace.add_panel(panel, window, cx);
            workspace.open_panel::<ProjectPanel>(window, cx);
        })
        .log_err();
    cx.run_until_parked();

    let open_file_task = frame_window
        .update(cx, |workspace, window, cx| {
            let worktree = workspace.project().read(cx).worktrees(cx).next()?;
            let worktree_id = worktree.read(cx).id();
            let rel_path: std::sync::Arc<util::rel_path::RelPath> =
                util::rel_path::rel_path("src/main.rs").into();
            let project_path: project::ProjectPath = (worktree_id, rel_path).into();
            Some(workspace.open_path(project_path, None, true, window, cx))
        })
        .log_err()
        .flatten();

    if let Some(task) = open_file_task {
        cx.background_executor.allow_parking();
        let block_result = cx.foreground_executor.block_test(task);
        cx.background_executor.forbid_parking();
        if let Ok(item) = block_result {
            frame_window
                .update(cx, |workspace, window, cx| {
                    let pane = workspace.active_pane().clone();
                    pane.update(cx, |pane, cx| {
                        if let Some(index) = pane.index_for_item(item.as_ref()) {
                            pane.activate_item(index, true, true, window, cx);
                        }
                    });
                })
                .log_err();
        }
    }
    cx.run_until_parked();

    let result = run_visual_test(test_name, frame_window.into(), cx, update_baseline);

    frame_window
        .update(cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                let worktree_ids: Vec<_> =
                    project.worktrees(cx).map(|wt| wt.read(cx).id()).collect();
                for id in worktree_ids {
                    project.remove_worktree(id, cx);
                }
            });
        })
        .log_err();
    cx.run_until_parked();

    cx.update_window(frame_window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    result
}

#[cfg(target_os = "macos")]
enum TestResult {
    Passed,
    BaselineUpdated(PathBuf),
}

#[cfg(target_os = "macos")]
fn run_visual_test(
    test_name: &str,
    window: gpui::AnyWindowHandle,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    let baseline_path = get_baseline_path(test_name);
    run_visual_test_against(test_name, &baseline_path, window, cx, update_baseline)
}

#[cfg(target_os = "macos")]
fn run_visual_test_against(
    test_name: &str,
    baseline_path: &Path,
    window: gpui::AnyWindowHandle,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    // Ensure all pending work is done
    cx.run_until_parked();

    // Refresh the window to ensure it's fully rendered
    cx.update_window(window, |_, window, _cx| {
        window.refresh();
    })?;

    cx.run_until_parked();

    // Capture the screenshot using direct texture capture
    let screenshot = cx.capture_screenshot(window)?;

    let output_dir = std::env::var("VISUAL_TEST_OUTPUT_DIR")
        .unwrap_or_else(|_| "target/visual_tests".to_string());
    let output_path = PathBuf::from(&output_dir).join(format!("{}.png", test_name));

    // Card test names contain a `/`, so the card's own output folder must exist too.
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Always save the current screenshot
    screenshot.save(&output_path)?;
    println!("  Screenshot saved to: {}", output_path.display());

    if update_baseline {
        // Update the baseline
        if let Some(parent) = baseline_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        screenshot.save(baseline_path)?;
        println!("  Baseline updated: {}", baseline_path.display());
        return Ok(TestResult::BaselineUpdated(baseline_path.to_path_buf()));
    }

    if !baseline_path.exists() {
        return Err(anyhow::anyhow!(
            "missing baseline {}, run with UPDATE_BASELINES=1",
            baseline_path.display()
        ));
    }

    let baseline = image::open(baseline_path)?.to_rgba8();
    let comparison = compare_images(&screenshot, &baseline);

    println!(
        "  Match: {:.2}% ({} different pixels)",
        comparison.match_percentage * 100.0,
        comparison.diff_pixel_count
    );

    let diff_pixel_count = u64::from(comparison.diff_pixel_count);
    let total_pixels = u64::from(comparison.total_pixels);
    if visual_cards::within_diff_threshold(diff_pixel_count, total_pixels) {
        Ok(TestResult::Passed)
    } else {
        // Save diff image
        let diff_path = PathBuf::from(&output_dir).join(format!("{}_diff.png", test_name));
        comparison.diff_image.save(&diff_path)?;
        println!("  Diff image saved to: {}", diff_path.display());

        Err(anyhow::anyhow!(
            "Image mismatch: {:.2}% of pixels differ (allowed: {:.2}%)",
            visual_cards::diff_ratio(diff_pixel_count, total_pixels) * 100.0,
            visual_cards::MAX_DIFF_RATIO * 100.0
        ))
    }
}

#[cfg(target_os = "macos")]
fn baseline_root() -> PathBuf {
    // Get the workspace root (where Cargo.toml is)
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    let workspace_root = PathBuf::from(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

    workspace_root.join(BASELINE_DIR)
}

#[cfg(target_os = "macos")]
fn get_baseline_path(test_name: &str) -> PathBuf {
    baseline_root().join(format!("{}.png", test_name))
}

#[cfg(target_os = "macos")]
struct ImageComparison {
    match_percentage: f64,
    diff_image: image::RgbaImage,
    diff_pixel_count: u32,
    total_pixels: u32,
}

#[cfg(target_os = "macos")]
fn compare_images(actual: &image::RgbaImage, expected: &image::RgbaImage) -> ImageComparison {
    let width = actual.width().max(expected.width());
    let height = actual.height().max(expected.height());
    let total_pixels = width * height;

    let mut diff_image = image::RgbaImage::new(width, height);
    let mut matching_pixels = 0u32;

    for y in 0..height {
        for x in 0..width {
            let actual_pixel = if x < actual.width() && y < actual.height() {
                *actual.get_pixel(x, y)
            } else {
                image::Rgba([0, 0, 0, 0])
            };

            let expected_pixel = if x < expected.width() && y < expected.height() {
                *expected.get_pixel(x, y)
            } else {
                image::Rgba([0, 0, 0, 0])
            };

            if x < actual.width()
                && y < actual.height()
                && x < expected.width()
                && y < expected.height()
                && pixels_are_similar(&actual_pixel, &expected_pixel)
            {
                matching_pixels += 1;
                // Semi-transparent green for matching pixels
                diff_image.put_pixel(x, y, image::Rgba([0, 255, 0, 64]));
            } else {
                // Bright red for differing pixels
                diff_image.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }
    }

    let match_percentage = matching_pixels as f64 / total_pixels as f64;
    let diff_pixel_count = total_pixels - matching_pixels;

    ImageComparison {
        match_percentage,
        diff_image,
        diff_pixel_count,
        total_pixels,
    }
}

#[cfg(target_os = "macos")]
fn pixels_are_similar(a: &image::Rgba<u8>, b: &image::Rgba<u8>) -> bool {
    const TOLERANCE: i16 = 2;
    (a.0[0] as i16 - b.0[0] as i16).abs() <= TOLERANCE
        && (a.0[1] as i16 - b.0[1] as i16).abs() <= TOLERANCE
        && (a.0[2] as i16 - b.0[2] as i16).abs() <= TOLERANCE
        && (a.0[3] as i16 - b.0[3] as i16).abs() <= TOLERANCE
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn different_dimensions_do_not_match() {
        let actual = image::RgbaImage::new(1, 1);
        let expected = image::RgbaImage::new(2, 1);
        let comparison = compare_images(&actual, &expected);
        assert!(!visual_cards::within_diff_threshold(
            u64::from(comparison.diff_pixel_count),
            u64::from(comparison.total_pixels),
        ));
    }
}

#[cfg(target_os = "macos")]
fn create_test_files(project_path: &Path) {
    // Create src directory
    let src_dir = project_path.join("src");
    std::fs::create_dir_all(&src_dir).expect("Failed to create src directory");

    // Create main.rs
    let main_rs = r#"fn main() {
    println!("Hello, world!");

    let x = 42;
    let y = x * 2;

    if y > 50 {
        println!("y is greater than 50");
    } else {
        println!("y is not greater than 50");
    }

    for i in 0..10 {
        println!("i = {}", i);
    }
}

fn helper_function(a: i32, b: i32) -> i32 {
    a + b
}

struct MyStruct {
    field1: String,
    field2: i32,
}

impl MyStruct {
    fn new(name: &str, value: i32) -> Self {
        Self {
            field1: name.to_string(),
            field2: value,
        }
    }

    fn get_value(&self) -> i32 {
        self.field2
    }
}
"#;
    std::fs::write(src_dir.join("main.rs"), main_rs).expect("Failed to write main.rs");

    // Create lib.rs
    let lib_rs = r#"//! A sample library for visual testing

pub mod utils;

/// A public function in the library
pub fn library_function() -> String {
    "Hello from lib".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_works() {
        assert_eq!(library_function(), "Hello from lib");
    }
}
"#;
    std::fs::write(src_dir.join("lib.rs"), lib_rs).expect("Failed to write lib.rs");

    // Create utils.rs
    let utils_rs = r#"//! Utility functions

/// Format a number with commas
pub fn format_number(n: u64) -> String {
    let s = n.to_string();
    let mut result = String::new();
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result.chars().rev().collect()
}

/// Calculate fibonacci number
pub fn fibonacci(n: u32) -> u64 {
    match n {
        0 => 0,
        1 => 1,
        _ => fibonacci(n - 1) + fibonacci(n - 2),
    }
}
"#;
    std::fs::write(src_dir.join("utils.rs"), utils_rs).expect("Failed to write utils.rs");

    // Create Cargo.toml
    let cargo_toml = r#"[package]
name = "test_project"
version = "0.1.0"
edition = "2021"

[dependencies]
"#;
    std::fs::write(project_path.join("Cargo.toml"), cargo_toml)
        .expect("Failed to write Cargo.toml");

    // Create README.md
    let readme = r#"# Test Project

This is a test project for visual testing of Moon.

## Features

- Feature 1
- Feature 2
- Feature 3

## Usage

```bash
cargo run
```
"#;
    std::fs::write(project_path.join("README.md"), readme).expect("Failed to write README.md");
}

#[cfg(target_os = "macos")]
fn init_app_state(cx: &mut App) -> Arc<AppState> {
    use fs::Fs;
    use node_runtime::NodeRuntime;
    use session::Session;
    use settings::SettingsStore;

    if !cx.has_global::<SettingsStore>() {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
    }

    // Use the real filesystem instead of FakeFs so we can access actual files on disk
    let fs: Arc<dyn Fs> = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
    <dyn Fs>::set_global(fs.clone(), cx);

    let languages = Arc::new(language::LanguageRegistry::test(
        cx.background_executor().clone(),
    ));
    let http_client = http_client::FakeHttpClient::with_404_response();
    let client = client::Client::new(http_client);
    let session = cx.new(|cx| session::AppSession::new(Session::test(), cx));
    let user_store = cx.new(|cx| client::UserStore::new(client.clone(), cx));
    let workspace_store = cx.new(|cx| workspace::WorkspaceStore::new(cx));

    theme_settings::init(theme::LoadThemes::JustBase, cx);

    let app_state = Arc::new(AppState {
        client,
        fs,
        languages,
        user_store,
        workspace_store,
        node_runtime: NodeRuntime::unavailable(),
        build_window_options: |_, _| Default::default(),
        session,
    });
    AppState::set_global(app_state.clone(), cx);
    app_state
}

/// Runs visual tests for breakpoint hover states in the editor gutter.
///
/// This test captures three states:
/// 1. Gutter with line numbers, no breakpoint hover (baseline)
/// 2. Gutter with breakpoint hover indicator (gray circle)
/// 3. Gutter with breakpoint hover AND tooltip
#[cfg(target_os = "macos")]
fn run_breakpoint_hover_visual_tests(
    app_state: Arc<AppState>,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    // Create a temporary directory with a simple test file
    let temp_dir = tempfile::tempdir()?;
    let temp_path = temp_dir.keep();
    let canonical_temp = temp_path.canonicalize()?;
    let project_path = canonical_temp.join("project");
    std::fs::create_dir_all(&project_path)?;

    // Create a simple file with a few lines
    let src_dir = project_path.join("src");
    std::fs::create_dir_all(&src_dir)?;

    let test_content = r#"fn main() {
    println!("Hello");
    let x = 42;
}
"#;
    std::fs::write(src_dir.join("test.rs"), test_content)?;

    // Create a small window - just big enough to show gutter and a few lines
    let window_size = size(px(300.0), px(200.0));
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: window_size,
    };

    // Create project
    let project = cx.update(|cx| {
        project::Project::local(
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            None,
            project::LocalProjectFlags {
                init_worktree_trust: false,
                ..Default::default()
            },
            cx,
        )
    });

    // Open workspace window
    let workspace_window: WindowHandle<Workspace> = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
                    })
                },
            )
        })
        .context("Failed to open breakpoint test window")?;

    cx.run_until_parked();

    // Add the project as a worktree
    let add_worktree_task = workspace_window
        .update(cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                project.find_or_create_worktree(&project_path, true, cx)
            })
        })
        .context("Failed to start adding worktree")?;

    cx.background_executor.allow_parking();
    let worktree_result = cx.foreground_executor.block_test(add_worktree_task);
    cx.background_executor.forbid_parking();
    worktree_result.context("Failed to add worktree")?;

    cx.run_until_parked();

    // Open the test file
    let open_file_task = workspace_window
        .update(cx, |workspace, window, cx| {
            let worktree = workspace.project().read(cx).worktrees(cx).next();
            if let Some(worktree) = worktree {
                let worktree_id = worktree.read(cx).id();
                let rel_path: std::sync::Arc<util::rel_path::RelPath> =
                    util::rel_path::rel_path("src/test.rs").into();
                let project_path: project::ProjectPath = (worktree_id, rel_path).into();
                Some(workspace.open_path(project_path, None, true, window, cx))
            } else {
                None
            }
        })
        .log_err()
        .flatten();

    if let Some(task) = open_file_task {
        cx.background_executor.allow_parking();
        cx.foreground_executor.block_test(task).log_err();
        cx.background_executor.forbid_parking();
    }

    cx.run_until_parked();

    // Wait for the editor to fully load
    for _ in 0..10 {
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    // Refresh window
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.refresh();
    })?;

    cx.run_until_parked();

    // Test 1: Gutter visible with line numbers, no breakpoint hover
    let test1_result = run_visual_test(
        "breakpoint_hover_none",
        workspace_window.into(),
        cx,
        update_baseline,
    )?;

    // Test 2: Breakpoint hover indicator (circle) visible
    // The gutter is on the left side. We need to position the mouse over the gutter area
    // for line 1. The breakpoint indicator appears in the leftmost part of the gutter.
    //
    // The breakpoint hover requires multiple steps:
    // 1. Draw to register mouse listeners
    // 2. Mouse move to trigger gutter_hovered and create GutterHoverButton
    // 3. Wait 200ms for is_active to become true
    // 4. Draw again to render the indicator
    //
    // The gutter_position should be in the gutter area to trigger the gutter hover button.
    // The button_position should be directly over the breakpoint icon button for tooltip hover.
    // Based on debug output: button is at origin=(3.12, 66.5) with size=(14, 16)
    let gutter_position = point(px(30.0), px(85.0));
    let button_position = point(px(10.0), px(75.0)); // Center of the breakpoint button

    // Step 1: Initial draw to register mouse listeners
    cx.update_window(workspace_window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;
    cx.run_until_parked();

    // Step 2: Simulate mouse move into gutter area
    cx.simulate_mouse_move(
        workspace_window.into(),
        gutter_position,
        None,
        Modifiers::default(),
    );

    // Step 3: Advance clock past 200ms debounce
    cx.advance_clock(Duration::from_millis(300));
    cx.run_until_parked();

    // Step 4: Draw again to pick up the indicator state change
    cx.update_window(workspace_window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;
    cx.run_until_parked();

    // Step 5: Another mouse move to keep hover state active
    cx.simulate_mouse_move(
        workspace_window.into(),
        gutter_position,
        None,
        Modifiers::default(),
    );

    // Step 6: Final draw
    cx.update_window(workspace_window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;
    cx.run_until_parked();

    let test2_result = run_visual_test(
        "breakpoint_hover_circle",
        workspace_window.into(),
        cx,
        update_baseline,
    )?;

    // Test 3: Breakpoint hover with tooltip visible
    // The tooltip delay is 500ms (TOOLTIP_SHOW_DELAY constant)
    // We need to position the mouse directly over the breakpoint button for the tooltip to show.
    // The button hitbox is approximately at (3.12, 66.5) with size (14, 16).

    // Move mouse directly over the button to trigger tooltip hover
    cx.simulate_mouse_move(
        workspace_window.into(),
        button_position,
        None,
        Modifiers::default(),
    );

    // Draw to register the button's tooltip hover listener
    cx.update_window(workspace_window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;
    cx.run_until_parked();

    // Move mouse over button again to trigger tooltip scheduling
    cx.simulate_mouse_move(
        workspace_window.into(),
        button_position,
        None,
        Modifiers::default(),
    );

    // Advance clock past TOOLTIP_SHOW_DELAY (500ms)
    cx.advance_clock(TOOLTIP_SHOW_DELAY + Duration::from_millis(100));
    cx.run_until_parked();

    // Draw to render the tooltip
    cx.update_window(workspace_window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;
    cx.run_until_parked();

    // Refresh window
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.refresh();
    })?;

    cx.run_until_parked();

    let test3_result = run_visual_test(
        "breakpoint_hover_tooltip",
        workspace_window.into(),
        cx,
        update_baseline,
    )?;

    // Clean up: remove worktrees to stop background scanning
    workspace_window
        .update(cx, |workspace, _window, cx| {
            let project = workspace.project().clone();
            project.update(cx, |project, cx| {
                let worktree_ids: Vec<_> =
                    project.worktrees(cx).map(|wt| wt.read(cx).id()).collect();
                for id in worktree_ids {
                    project.remove_worktree(id, cx);
                }
            });
        })
        .log_err();

    cx.run_until_parked();

    // Close the window
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();

    cx.run_until_parked();

    // Give background tasks time to finish
    for _ in 0..15 {
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    // Return combined result
    match (&test1_result, &test2_result, &test3_result) {
        (TestResult::Passed, TestResult::Passed, TestResult::Passed) => Ok(TestResult::Passed),
        (TestResult::BaselineUpdated(p), _, _)
        | (_, TestResult::BaselineUpdated(p), _)
        | (_, _, TestResult::BaselineUpdated(p)) => Ok(TestResult::BaselineUpdated(p.clone())),
    }
}

/// Runs visual tests for the settings UI sub-page auto-open feature.
///
/// This test verifies that when opening settings via OpenSettingsAt with a path
/// that maps to a single SubPageLink, the sub-page is automatically opened.
///
/// This test captures two states:
/// 1. Settings opened with a path that maps to multiple items (no auto-open)
/// 2. Settings opened with a path that maps to a single SubPageLink (auto-opens sub-page)
#[cfg(target_os = "macos")]
fn run_settings_ui_subpage_visual_tests(
    app_state: Arc<AppState>,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    // Create a workspace window for dispatching actions
    let window_size = size(px(1280.0), px(800.0));
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: window_size,
    };

    let project = cx.update(|cx| {
        project::Project::local(
            app_state.client.clone(),
            app_state.node_runtime.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            None,
            project::LocalProjectFlags {
                init_worktree_trust: false,
                ..Default::default()
            },
            cx,
        )
    });

    let workspace_window: WindowHandle<MultiWorkspace> = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |window, cx| {
                    let workspace = cx.new(|cx| {
                        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
                    });
                    cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
                },
            )
        })
        .context("Failed to open workspace window")?;

    cx.run_until_parked();

    // Test 1: Open settings with a path that maps to multiple items (e.g., "git")
    // This should NOT auto-open a sub-page since multiple items match
    workspace_window
        .update(cx, |_workspace, window, cx| {
            window.dispatch_action(
                Box::new(OpenSettingsAt {
                    path: "git".to_string(),
                    target: None,
                }),
                cx,
            );
        })
        .context("Failed to dispatch OpenSettingsAt for multiple items")?;

    cx.run_until_parked();

    // Find the settings window
    let settings_window_1 = cx
        .update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<SettingsWindow>())
        })
        .context("Settings window not found")?;

    // Refresh and capture screenshot
    cx.update_window(settings_window_1.into(), |_, window, _cx| {
        window.refresh();
    })?;
    cx.run_until_parked();

    let test1_result = run_visual_test(
        "settings_ui_no_auto_open",
        settings_window_1.into(),
        cx,
        update_baseline,
    )?;

    // Close the settings window
    cx.update_window(settings_window_1.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    // Test 2: Open settings with a path that maps to a single SubPageLink
    // "languages.Plain Text" maps to the "Plain Text" language SubPageLink
    // This should auto-open the sub-page
    workspace_window
        .update(cx, |_workspace, window, cx| {
            window.dispatch_action(
                Box::new(OpenSettingsAt {
                    path: "languages.Plain Text".to_string(),
                    target: None,
                }),
                cx,
            );
        })
        .context("Failed to dispatch OpenSettingsAt for single SubPageLink")?;

    cx.run_until_parked();

    // Find the new settings window
    let settings_window_2 = cx
        .update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<SettingsWindow>())
        })
        .context("Settings window not found for sub-page test")?;

    // Refresh and capture screenshot
    cx.update_window(settings_window_2.into(), |_, window, _cx| {
        window.refresh();
    })?;
    cx.run_until_parked();

    let test2_result = run_visual_test(
        "settings_ui_subpage_auto_open",
        settings_window_2.into(),
        cx,
        update_baseline,
    )?;

    // Clean up: close the settings window
    cx.update_window(settings_window_2.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    // Clean up: close the workspace window
    cx.update_window(workspace_window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    // Give background tasks time to finish
    for _ in 0..5 {
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    // Return combined result
    match (&test1_result, &test2_result) {
        (TestResult::Passed, TestResult::Passed) => Ok(TestResult::Passed),
        (TestResult::BaselineUpdated(p), _) | (_, TestResult::BaselineUpdated(p)) => {
            Ok(TestResult::BaselineUpdated(p.clone()))
        }
    }
}

#[cfg(target_os = "macos")]
struct ErrorWrappingTestView;

#[cfg(target_os = "macos")]
impl gpui::Render for ErrorWrappingTestView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use ui::{Button, Callout, IconName, LabelSize, Severity, prelude::*, v_flex};

        let long_error_message = "Rate limit reached for gpt-5.2-codex in organization \
            org-QmYpir6k6dkULKU1XUSN6pal on tokens per min (TPM): Limit 500000, Used 442480, \
            Requested 59724. Please try again in 264ms. Visit \
            https://platform.openai.com/account/rate-limits to learn more.";

        let retry_description = "Retrying. Next attempt in 4 seconds (Attempt 1 of 2).";

        v_flex()
            .size_full()
            .bg(cx.theme().colors().background)
            .p_4()
            .gap_4()
            .child(
                Callout::new()
                    .icon(IconName::Warning)
                    .severity(Severity::Warning)
                    .title(long_error_message)
                    .description(retry_description),
            )
            .child(
                Callout::new()
                    .severity(Severity::Error)
                    .icon(IconName::XCircle)
                    .title("An Error Happened")
                    .description(long_error_message)
                    .actions_slot(Button::new("dismiss", "Dismiss").label_size(LabelSize::Small)),
            )
            .child(
                Callout::new()
                    .severity(Severity::Error)
                    .icon(IconName::XCircle)
                    .title(long_error_message)
                    .actions_slot(Button::new("retry", "Retry").label_size(LabelSize::Small)),
            )
    }
}

#[cfg(target_os = "macos")]
fn run_error_wrapping_visual_tests(
    _app_state: Arc<AppState>,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    let window_size = size(px(500.0), px(400.0));
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: window_size,
    };

    let window = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |_window, cx| cx.new(|_| ErrorWrappingTestView),
            )
        })
        .context("Failed to open error wrapping test window")?;

    cx.run_until_parked();

    cx.update_window(window.into(), |_, window, _cx| {
        window.refresh();
    })?;

    cx.run_until_parked();

    let test_result =
        run_visual_test("error_message_wrapping", window.into(), cx, update_baseline)?;

    cx.update_window(window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();

    cx.run_until_parked();

    for _ in 0..15 {
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    Ok(test_result)
}

#[cfg(target_os = "macos")]
struct MoonComponentsTestView;

#[cfg(target_os = "macos")]
impl gpui::Render for MoonComponentsTestView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use agent_ui::{AgentErrorAction, AgentErrorBlock, ToolKind, ToolRowFrame, ToolRowStatus};
        use std::f32::consts::FRAC_PI_2;
        use ui::{
            AgentAvatar, AgentAvatarSize, AgentAvatarState, Button, ButtonSize, ButtonStyle,
            IconName, MoonDialog, MoonStatus, PhaseLoader, PhaseLoaderMode, PhaseLoaderVariant,
            StatusGlyph, StatusGlyphKind, StatusPill, UsageRing, UsageRingSize, h_flex, prelude::*,
            v_flex,
        };

        v_flex()
            .size_full()
            .bg(cx.theme().colors().background)
            .p(px(16.0))
            .gap(px(12.0))
            .child(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        Button::new("btn_human", "Allow once")
                            .style(ButtonStyle::PrimaryHuman)
                            .size(ButtonSize::Medium),
                    )
                    .child(
                        Button::new("btn_agent", "Ask Claude")
                            .style(ButtonStyle::PrimaryAgent)
                            .size(ButtonSize::Medium),
                    )
                    .child(
                        Button::new("btn_secondary", "Cancel")
                            .style(ButtonStyle::Secondary)
                            .size(ButtonSize::Medium),
                    )
                    .child(
                        Button::new("btn_danger", "Discard")
                            .style(ButtonStyle::Danger)
                            .size(ButtonSize::Medium),
                    )
                    .child(
                        Button::new("btn_danger_solid", "Discard 7 files")
                            .style(ButtonStyle::DangerSolid)
                            .size(ButtonSize::Medium),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(14.0))
                    .items_center()
                    .child(
                        PhaseLoader::new("pl_human")
                            .size(px(16.0))
                            .phase_override(0.25),
                    )
                    .child(
                        PhaseLoader::new("pl_agent")
                            .size(px(16.0))
                            .variant(PhaseLoaderVariant::Agent)
                            .phase_override(0.70),
                    )
                    .child(PhaseLoader::determinate("pl_det_0", 0.0).size(px(18.0)))
                    .child(PhaseLoader::determinate("pl_det_50", 0.5).size(px(18.0)))
                    .child(PhaseLoader::determinate("pl_det_100", 1.0).size(px(18.0)))
                    .child(
                        PhaseLoader::new("pl_err")
                            .mode(PhaseLoaderMode::Error)
                            .size(px(18.0)),
                    )
                    .child(
                        AgentAvatar::new("av_idle", "Claude Code")
                            .provider_icon(IconName::AgentClaude)
                            .size(AgentAvatarSize::Transcript24)
                            .state(AgentAvatarState::Idle),
                    )
                    .child(
                        AgentAvatar::new("av_running", "Claude Code")
                            .provider_icon(IconName::AgentClaude)
                            .size(AgentAvatarSize::Transcript24)
                            .state(AgentAvatarState::Running)
                            .orbit_angle(-FRAC_PI_2 + 0.9),
                    )
                    .child(
                        AgentAvatar::new("av_needs_you", "Codex")
                            .provider_icon(IconName::AgentCodex)
                            .size(AgentAvatarSize::Transcript24)
                            .state(AgentAvatarState::NeedsYou),
                    )
                    .child(
                        AgentAvatar::new("av_done", "Antigravity")
                            .provider_icon(IconName::AgentAntigravity)
                            .size(AgentAvatarSize::Transcript24)
                            .state(AgentAvatarState::Done),
                    )
                    .child(
                        AgentAvatar::new("av_error", "OpenCode")
                            .provider_icon(IconName::AgentOpencode)
                            .size(AgentAvatarSize::Transcript24)
                            .state(AgentAvatarState::Error),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(10.0))
                    .items_center()
                    .child(UsageRing::new(0.32).id("ur_32"))
                    .child(UsageRing::new(0.62).id("ur_62"))
                    .child(UsageRing::new(0.82).id("ur_82"))
                    .child(UsageRing::new(0.94).id("ur_94"))
                    .child(
                        UsageRing::new(0.80)
                            .id("ur_lg_80")
                            .size(UsageRingSize::Lg32),
                    )
                    .child(StatusPill::from_status(MoonStatus::Ready))
                    .child(
                        StatusPill::from_status(MoonStatus::Running)
                            .detail(Some("2m".into()))
                            .static_phase(0.3),
                    )
                    .child(StatusPill::from_status(MoonStatus::NeedsYou))
                    .child(StatusPill::from_status(MoonStatus::NeedsSignIn))
                    .child(StatusPill::from_status(MoonStatus::Error))
                    .child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed))
                    .child(StatusGlyph::new(StatusGlyphKind::AgentConflicted)),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap(px(8.0))
                            .child(
                                ToolRowFrame::new("tool_running", "Running")
                                    .tool_kind(ToolKind::Bash)
                                    .target_mono("cargo test -p ui")
                                    .meta("12s")
                                    .status(ToolRowStatus::Running)
                                    .static_phase(0.35),
                            )
                            .child(
                                ToolRowFrame::new("tool_approval", "Claude wants to run")
                                    .tool_kind(ToolKind::Bash)
                                    .target_mono("rm -rf target/")
                                    .status(ToolRowStatus::NeedsPermission { destructive: true })
                                    .show_always_allow(true),
                            )
                            .child(
                                AgentErrorBlock::new(
                                    "agent_err",
                                    "OpenCode",
                                    "Couldn't start OpenCode",
                                    "`opencode` was not found in PATH. Install it or set the path in Settings › Agents.",
                                )
                                .provider_icon(IconName::AgentOpencode)
                                .reassurance("Your 3 unreviewed changes are safe in Review.")
                                .log_lines([
                                    "exec: opencode --stdio: ENOENT",
                                    "PATH=/usr/local/bin:/usr/bin:/bin",
                                ])
                                .action(AgentErrorAction::restart_agent(
                                    "err_restart",
                                    "Restart session",
                                ))
                                .action(AgentErrorAction::secondary(
                                    "err_settings",
                                    "Open settings",
                                )),
                            ),
                    )
                    .child(
                        MoonDialog::eclipse_confirm(
                            "eclipse_dialog",
                            "Discard all changes in 7 files?",
                            "Discard 7 files",
                            |_, _, _| {},
                            |_, _, _| {},
                        )
                        .body("This can't be undone.")
                        .affected_items([
                            "crates/ui/src/components/modal.rs",
                            "crates/ui/src/components/agent_avatar.rs",
                            "crates/ui/src/components/moon_badges.rs",
                            "agents/agent_ui/src/tool_row.rs",
                            "agents/agent_ui/src/agent_error.rs",
                            "crates/ui/src/components/progress/phase_loader.rs",
                            "crates/ui/src/components/progress/usage_ring.rs",
                        ]),
                    ),
            )
    }
}

#[cfg(target_os = "macos")]
fn run_moon_component_visual_test(
    test_name: &str,
    theme_name: &str,
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    cx.update(|cx| {
        let selected_theme = theme::ThemeRegistry::global(cx).get(theme_name)?;
        let selected_theme = theme_settings::apply_increase_contrast(
            selected_theme,
            cx.accessibility_options().increase_contrast,
        );
        theme::GlobalTheme::update_theme(cx, selected_theme);
        cx.refresh_windows();
        Ok::<_, anyhow::Error>(())
    })?;
    cx.run_until_parked();

    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: size(px(1020.0), px(620.0)),
    };
    let window = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                |_window, cx| cx.new(|_| MoonComponentsTestView),
            )
        })
        .with_context(|| format!("Failed to open {test_name} window"))?;

    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _cx| {
        window.refresh();
    })?;
    cx.run_until_parked();

    let test_result = run_visual_test(test_name, window.into(), cx, update_baseline)?;

    cx.update_window(window.into(), |_, window, _cx| {
        window.remove_window();
    })
    .log_err();
    cx.run_until_parked();

    Ok(test_result)
}

#[cfg(target_os = "macos")]
struct VietnameseTestView;

#[cfg(target_os = "macos")]
impl gpui::Render for VietnameseTestView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use ui::{Button, Label, prelude::*, v_flex};
        v_flex()
            .size_full()
            .bg(cx.theme().colors().background)
            .p(px(32.0))
            .gap(px(16.0))
            .child(onboarding::welcome_headline())
            .child(Button::new(
                "begin",
                ui_text::text!(id = "onboarding.welcome.cta", "Begin setup"),
            ))
            .child(Label::new(ui_text::text!(
                id = "empty.files.no_folder.title",
                "No sky to map"
            )))
            .child(Label::new(ui_text::text!(
                id = "empty.files.no_folder.sub",
                "Open a folder to see its files here. ⌘O"
            )))
            .child(Label::new(ui_text::text!(
                id = "review.commit_guard.title",
                "Review agent changes before committing"
            )))
    }
}

#[cfg(target_os = "macos")]
fn run_vietnamese_visual_test(
    cx: &mut VisualTestAppContext,
    update_baseline: bool,
) -> Result<TestResult> {
    anyhow::ensure!(
        ui::MoonStatus::NeedsYou.default_label() == "Cần bạn"
            && ui::MoonStatus::NeedsSignIn.default_label() == "Đăng nhập",
        "Vietnamese agent status labels do not match the catalog"
    );
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: size(px(1020.0), px(620.0)),
    };
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            },
            |_window, cx| cx.new(|_| VietnameseTestView),
        )
    })?;
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, _cx| window.refresh())?;
    cx.run_until_parked();
    let result = run_visual_test("moon_vietnamese", window.into(), cx, update_baseline);
    cx.update_window(window.into(), |_, window, _cx| window.remove_window())
        .log_err();
    result
}
