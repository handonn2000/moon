//! Setting fields are plain function pointers, so each agent's fields are instantiated by its
//! position among the declared agents. Agents past `MAX_AGENTS`, and options past `MAX_OPTIONS`,
//! keep working from the settings file but are not shown on the page.

use std::{collections::HashMap, sync::OnceLock};

use agent_chat_settings_content::{
    AgentChatAgentContent, AgentChatSettingsContent, AgentPermissionDefault,
    AgentSettingsDeclaration, agent_settings_declaration, agent_settings_declarations,
};
use gpui::{App, BorrowAppContext as _, ClipboardItem, FontWeight, Global, SharedString, Task};
use serde_json::Value;
use settings::{SettingsContent, SettingsStore};
use ui::{AgentBadge, StatusPill, StatusTone, prelude::*};

use crate::{SettingField, SettingItem, SettingsFieldMetadata, SettingsPageItem, USER};

const MAX_AGENTS: usize = 8;
const MAX_OPTIONS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAvailability {
    Unregistered,
    MissingExecutable,
    ExecutableFound,
    NotVerified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProviderMetadata {
    pub id: SharedString,
    pub display_name: SharedString,
    pub icon: Option<IconName>,
    pub brand_rgb: Option<u32>,
    pub install_hint: Option<SharedString>,
    pub install_command: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentCheckReport {
    pub availability: AgentAvailability,
    pub executable_path: Option<SharedString>,
    pub binary_version: Option<SharedString>,
}

type CheckAvailability = fn(&str, &mut App) -> Task<AgentCheckReport>;

pub(crate) struct AgentProviders {
    registered: Vec<AgentProviderMetadata>,
    check: CheckAvailability,
    results: HashMap<SharedString, AgentCheckReport>,
    pending: HashMap<SharedString, Task<()>>,
    selected_provider: Option<SharedString>,
}

impl Global for AgentProviders {}

pub fn set_agent_providers(
    registered: Vec<AgentProviderMetadata>,
    check: CheckAvailability,
    cx: &mut App,
) {
    let selected_provider = registered.first().map(|provider| provider.id.clone());
    cx.set_global(AgentProviders {
        registered,
        check,
        results: HashMap::new(),
        pending: HashMap::new(),
        selected_provider,
    });
}

impl AgentProviders {
    fn select(id: SharedString, cx: &mut App) {
        let Some(providers) = cx.try_global::<Self>() else {
            return;
        };
        if !providers
            .registered
            .iter()
            .any(|provider| provider.id == id)
            || providers.selected_provider.as_ref() == Some(&id)
        {
            return;
        }
        cx.update_global::<Self, _>(|providers, cx| {
            providers.selected_provider = Some(id);
            cx.refresh_windows();
        });
    }

    fn selected_provider(&self) -> Option<&AgentProviderMetadata> {
        self.selected_provider
            .as_ref()
            .and_then(|id| self.registered.iter().find(|provider| &provider.id == id))
            .or_else(|| self.registered.first())
    }

    fn check(id: SharedString, cx: &mut App) {
        let Some(providers) = cx.try_global::<Self>() else {
            return;
        };
        if providers.pending.contains_key(&id)
            || !providers
                .registered
                .iter()
                .any(|provider| provider.id == id)
        {
            return;
        }

        let check = (providers.check)(&id, cx);
        let task = cx.spawn({
            let id = id.clone();
            async move |cx| {
                let result = check.await;
                cx.update_global::<Self, _>(|providers, cx| {
                    cx.refresh_windows();
                    providers.pending.remove(&id);
                    providers.results.insert(id, result);
                });
            }
        });
        cx.update_global::<Self, _>(|providers, cx| {
            cx.refresh_windows();
            providers.pending.insert(id, task);
        });
    }
}

fn availability_text(result: Option<AgentAvailability>, checking: bool) -> SharedString {
    if checking {
        return ui_text::text!("Checking for the CLI…");
    }
    match result {
        None => ui_text::text!("Not checked"),
        Some(AgentAvailability::Unregistered) => {
            ui_text::text!("Adapter unavailable. Check that its plugin loaded.")
        }
        Some(AgentAvailability::MissingExecutable) => {
            ui_text::text!("CLI not found. Install it or check your PATH, then try again.")
        }
        Some(AgentAvailability::ExecutableFound) => {
            ui_text::text!("CLI found. Sign-in is unverified.")
        }
        Some(AgentAvailability::NotVerified) => {
            ui_text::text!("Adapter registered. Sign-in is unverified.")
        }
    }
}

fn status_pill_spec(
    result: Option<AgentAvailability>,
    checking: bool,
) -> (StatusTone, SharedString) {
    if checking {
        return (StatusTone::Muted, ui_text::text!("Checking…"));
    }
    match result {
        None => (StatusTone::Muted, ui_text::text!("Not checked")),
        Some(AgentAvailability::ExecutableFound) => {
            (StatusTone::Success, ui_text::text!("CLI found"))
        }
        Some(AgentAvailability::NotVerified) => {
            (StatusTone::Warning, ui_text::text!("Sign-in unverified"))
        }
        Some(AgentAvailability::MissingExecutable) => {
            (StatusTone::Error, ui_text::text!("Not installed"))
        }
        Some(AgentAvailability::Unregistered) => (StatusTone::Muted, ui_text::text!("Unavailable")),
    }
}

fn format_selector_status(report: Option<&AgentCheckReport>, checking: bool) -> SharedString {
    if checking {
        return ui_text::text!("Checking…");
    }
    match report.map(|report| report.availability) {
        None => ui_text::text!("Not checked"),
        Some(AgentAvailability::ExecutableFound) => {
            if let Some(version) = report
                .and_then(|report| report.binary_version.as_deref())
                .filter(|version| !version.is_empty())
            {
                format!("{version} · CLI found").into()
            } else {
                ui_text::text!("CLI found")
            }
        }
        Some(AgentAvailability::NotVerified) => ui_text::text!("Sign-in unverified"),
        Some(AgentAvailability::MissingExecutable) => ui_text::text!("Not installed"),
        Some(AgentAvailability::Unregistered) => ui_text::text!("Unavailable"),
    }
}

fn unavailable_declarations(providers: &AgentProviders) -> Vec<SharedString> {
    declarations()
        .iter()
        .filter(|declaration| {
            !providers
                .registered
                .iter()
                .any(|provider| provider.id.as_str() == declaration.profile_id)
        })
        .map(|declaration| ui_text::SharedString::new_static(declaration.display_name))
        .collect()
}

pub(crate) fn render_agents_overview(cx: &App) -> impl IntoElement {
    let Some(providers) = cx.try_global::<AgentProviders>() else {
        return v_flex().child(Label::new(ui_text::text!(
            "Provider availability is unverified."
        )));
    };

    let colors = cx.theme().colors();
    let unavailable = unavailable_declarations(providers);
    let Some(selected) = providers.selected_provider() else {
        return v_flex()
            .gap_2()
            .child(Label::new(ui_text::text!(
                "No agent adapters are registered."
            )))
            .children(unavailable.into_iter().map(|name| {
                v_flex().child(Label::new(name)).child(
                    Label::new(availability_text(
                        Some(AgentAvailability::Unregistered),
                        false,
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
            }));
    };

    let selected_id = selected.id.clone();
    let selected_checking = providers.pending.contains_key(&selected_id);
    let selected_report = providers.results.get(&selected_id);
    let selected_availability = selected_report.map(|report| report.availability);
    let (selected_pill_tone, selected_pill_label) =
        status_pill_spec(selected_availability, selected_checking);

    let command_text: SharedString = match selected_report
        .and_then(|report| report.executable_path.as_ref())
        .filter(|path| !path.is_empty())
    {
        Some(path) => path.clone(),
        None if selected_checking => ui_text::text!("Checking…"),
        None if selected_availability == Some(AgentAvailability::MissingExecutable) => {
            ui_text::text!("Not found on PATH")
        }
        None => ui_text::text!("Not checked"),
    };
    let version_text: SharedString = selected_report
        .and_then(|report| report.binary_version.as_ref())
        .filter(|version| !version.is_empty())
        .cloned()
        .unwrap_or_else(|| ui_text::text!("—"));

    let show_install_box = selected_availability == Some(AgentAvailability::MissingExecutable)
        && (selected.install_command.is_some() || selected.install_hint.is_some());

    let declaration = declarations()
        .iter()
        .copied()
        .find(|declaration| declaration.profile_id == selected_id.as_str());
    let merged_settings = cx
        .try_global::<SettingsStore>()
        .map(SettingsStore::merged_settings);
    let agent_chat_settings =
        merged_settings.and_then(|settings| settings.namespace::<AgentChatSettingsContent>());

    let controls_card = {
        let mut card = v_flex()
            .min_w(px(230.))
            .flex_1()
            .p_3()
            .gap_1p5()
            .rounded_md()
            .bg(colors.surface_background)
            .border_1()
            .border_color(colors.border_variant)
            .child(
                Label::new(ui_text::text!("Agent controls"))
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
            );

        if let Some(declaration) = declaration {
            let permission = agent_chat_settings
                .and_then(|content| content.agent_default_permission(declaration.key))
                .copied()
                .unwrap_or_default();
            let permission_label: &'static str = permission.into();
            let shown = merged_settings
                .and_then(|settings| agent_content(settings, declaration.key))
                .and_then(AgentChatAgentContent::shown)
                .copied()
                .unwrap_or(true);

            card = card
                .child(control_summary_row(
                    ui_text::text!("Default permission"),
                    ui_text::SharedString::new_static(permission_label),
                ))
                .child(control_summary_row(
                    ui_text::text!("New chat menu"),
                    if shown {
                        ui_text::text!("Shown")
                    } else {
                        ui_text::text!("Hidden")
                    },
                ))
                .children(declaration.options.iter().take(MAX_OPTIONS).map(|option| {
                    let enabled = agent_chat_settings
                        .and_then(|content| content.agent_option(declaration, option.key))
                        .and_then(|value| value.as_bool())
                        .unwrap_or(option.default);
                    control_summary_row(
                        ui_text::SharedString::new_static(option.title),
                        if enabled {
                            ui_text::text!("Enabled")
                        } else {
                            ui_text::text!("Disabled")
                        },
                    )
                }))
                .child(
                    Label::new(ui_text::text!(
                        "Configure these defaults in the settings below."
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                );
        } else {
            card = card.child(
                Label::new(ui_text::text!(
                    "Configure this provider in the settings below."
                ))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            );
        }
        card
    };

    v_flex()
        .w_full()
        .gap_3()
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .children(providers.registered.iter().map(|provider| {
                    let id = provider.id.clone();
                    let is_selected = id == selected_id;
                    let checking = providers.pending.contains_key(&id);
                    let report = providers.results.get(&id);
                    let status_line = format_selector_status(report, checking);

                    v_flex()
                        .id(("agent-provider-card".into(), id.clone()))
                        .min_w(px(176.))
                        .flex_1()
                        .p_2p5()
                        .gap_1p5()
                        .rounded_lg()
                        .border_1()
                        .cursor_pointer()
                        .border_color(if is_selected {
                            colors.border_selected
                        } else {
                            colors.border_variant
                        })
                        .bg(if is_selected {
                            colors.elevated_surface_background
                        } else {
                            colors.surface_background
                        })
                        .hover(|style| style.bg(colors.elevated_surface_background))
                        .on_click({
                            let id = id.clone();
                            move |_, _, cx| AgentProviders::select(id.clone(), cx)
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    AgentBadge::new(provider.display_name.clone())
                                        .size(px(28.))
                                        .icon(provider.icon)
                                        .brand_rgb(provider.brand_rgb),
                                )
                                .when(is_selected, |row| {
                                    row.child(
                                        h_flex()
                                            .size(px(18.))
                                            .justify_center()
                                            .items_center()
                                            .rounded_full()
                                            .bg(colors.text_accent.opacity(0.16))
                                            .child(
                                                Icon::new(IconName::Check)
                                                    .size(IconSize::XSmall)
                                                    .color(Color::Accent),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            Label::new(provider.display_name.clone())
                                .weight(FontWeight::MEDIUM)
                                .truncate(),
                        )
                        .child(
                            Label::new(status_line)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        )
                })),
        )
        .child(
            v_flex()
                .w_full()
                .p_4()
                .gap_3()
                .rounded_lg()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_1()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    AgentBadge::new(selected.display_name.clone())
                                        .size(px(36.))
                                        .icon(selected.icon)
                                        .brand_rgb(selected.brand_rgb),
                                )
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            Label::new(selected.display_name.clone())
                                                .size(LabelSize::Large)
                                                .weight(FontWeight::SEMIBOLD)
                                                .truncate(),
                                        )
                                        .child(
                                            Label::new(availability_text(
                                                selected_availability,
                                                selected_checking,
                                            ))
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .child(
                                    StatusPill::new(selected_pill_label).tone(selected_pill_tone),
                                )
                                .child(
                                    Button::new(
                                        ("check-selected-agent-cli".into(), selected_id.clone()),
                                        ui_text::text!("Check CLI"),
                                    )
                                    .style(ButtonStyle::Outlined)
                                    .tab_index(0_isize)
                                    .disabled(selected_checking)
                                    .on_click({
                                        let id = selected_id.clone();
                                        move |_, _, cx| AgentProviders::check(id.clone(), cx)
                                    }),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_4()
                        .p_2p5()
                        .rounded_md()
                        .bg(colors.surface_background)
                        .border_1()
                        .border_color(colors.border_variant)
                        .child(
                            v_flex()
                                .min_w(px(200.))
                                .flex_1()
                                .gap_0p5()
                                .child(
                                    Label::new(ui_text::text!("Command"))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(command_text)
                                        .buffer_font(cx)
                                        .size(LabelSize::Small)
                                        .truncate(),
                                ),
                        )
                        .child(
                            v_flex()
                                .min_w(px(120.))
                                .gap_0p5()
                                .child(
                                    Label::new(ui_text::text!("Version"))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(version_text)
                                        .buffer_font(cx)
                                        .size(LabelSize::Small),
                                ),
                        ),
                )
                .when(show_install_box, |card| {
                    card.child(
                        v_flex()
                            .w_full()
                            .gap_1p5()
                            .p_2p5()
                            .rounded_md()
                            .bg(colors.surface_background)
                            .border_1()
                            .border_color(colors.border_variant)
                            .child(
                                Label::new(ui_text::text!("How to install"))
                                    .size(LabelSize::XSmall)
                                    .weight(FontWeight::MEDIUM),
                            )
                            .when_some(selected.install_hint.clone(), |box_el, hint| {
                                box_el.child(
                                    Label::new(hint).size(LabelSize::Small).color(Color::Muted),
                                )
                            })
                            .when_some(selected.install_command.clone(), |box_el, command| {
                                let command_to_copy = command.to_string();
                                box_el.child(
                                    h_flex()
                                        .w_full()
                                        .justify_between()
                                        .items_center()
                                        .gap_2()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded_sm()
                                        .bg(colors.elevated_surface_background)
                                        .border_1()
                                        .border_color(colors.border_variant)
                                        .child(
                                            Label::new(command)
                                                .buffer_font(cx)
                                                .size(LabelSize::Small)
                                                .truncate(),
                                        )
                                        .child(
                                            Button::new(
                                                (
                                                    "copy-selected-install-cmd".into(),
                                                    selected_id.clone(),
                                                ),
                                                ui_text::text!("Copy"),
                                            )
                                            .style(ButtonStyle::OutlinedGhost)
                                            .start_icon(
                                                Icon::new(IconName::Copy)
                                                    .size(IconSize::XSmall)
                                                    .color(Color::Muted),
                                            )
                                            .on_click(
                                                move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            command_to_copy.clone(),
                                                        ),
                                                    );
                                                },
                                            ),
                                        ),
                                )
                            }),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_stretch()
                        .gap_3()
                        .child(
                            v_flex()
                                .min_w(px(230.))
                                .flex_1()
                                .p_3()
                                .gap_1p5()
                                .rounded_md()
                                .bg(colors.surface_background)
                                .border_1()
                                .border_color(colors.border_variant)
                                .child(
                                    Label::new(ui_text::text!("Moon safeguards"))
                                        .size(LabelSize::Small)
                                        .weight(FontWeight::SEMIBOLD),
                                )
                                .child(safeguard_row(ui_text::text!(
                                    "Workspace trust is checked for new folders"
                                )))
                                .child(safeguard_row(ui_text::text!(
                                    "Sensitive tool calls prompt for permission"
                                )))
                                .child(safeguard_row(ui_text::text!(
                                    "You can stop any running turn immediately"
                                ))),
                        )
                        .child(controls_card),
                ),
        )
        .children(unavailable.into_iter().map(|name| {
            v_flex().child(Label::new(name)).child(
                Label::new(availability_text(
                    Some(AgentAvailability::Unregistered),
                    false,
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
        }))
}

fn safeguard_row(text: SharedString) -> impl IntoElement {
    h_flex()
        .items_start()
        .gap_1p5()
        .child(
            div().pt_0p5().child(
                Icon::new(IconName::Check)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            ),
        )
        .child(Label::new(text).size(LabelSize::XSmall).color(Color::Muted))
}

fn control_summary_row(label: SharedString, value: SharedString) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            Label::new(label)
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            Label::new(value)
                .size(LabelSize::XSmall)
                .weight(FontWeight::MEDIUM),
        )
}

type Pick<T> = fn(&SettingsContent) -> Option<&T>;
type Write<T> = fn(&mut SettingsContent, Option<T>, &App);

struct AgentPaths {
    shown: &'static str,
    permission: &'static str,
    options: Vec<&'static str>,
}

fn declarations() -> &'static [&'static AgentSettingsDeclaration] {
    static DECLARATIONS: OnceLock<Vec<&'static AgentSettingsDeclaration>> = OnceLock::new();
    DECLARATIONS.get_or_init(agent_settings_declarations)
}

fn declaration(index: usize) -> Option<&'static AgentSettingsDeclaration> {
    declarations().get(index).copied()
}

/// JSON paths are `&'static str`; there is one set per declared agent, made once.
fn paths() -> &'static [AgentPaths] {
    static PATHS: OnceLock<Vec<AgentPaths>> = OnceLock::new();
    PATHS.get_or_init(|| {
        let leak = |path: String| -> &'static str { Box::leak(path.into_boxed_str()) };
        declarations()
            .iter()
            .map(|declaration| AgentPaths {
                shown: leak(format!("agent_chat.agents.{}", declaration.key)),
                permission: leak(format!(
                    "agent_chat.agents.{}.default_permission",
                    declaration.key
                )),
                options: declaration
                    .options
                    .iter()
                    .map(|option| {
                        leak(format!(
                            "agent_chat.agents.{}.{}",
                            declaration.key, option.key
                        ))
                    })
                    .collect(),
            })
            .collect()
    })
}

/// The permission defaults an agent offers, from the JSON path of its permission setting.
pub(crate) fn permission_choices(json_path: &str) -> Option<&'static [AgentPermissionDefault]> {
    let key = json_path
        .strip_prefix("agent_chat.agents.")?
        .strip_suffix(".default_permission")?;
    Some(agent_settings_declaration(key)?.permission_defaults)
}

/// The agents a commit message can be written by, as settings keys and display names.
pub(crate) fn agent_keys_and_names() -> Vec<(&'static str, &'static str)> {
    declarations()
        .iter()
        .map(|declaration| (declaration.key, declaration.display_name))
        .collect()
}

fn agent_content<'a>(content: &'a SettingsContent, key: &str) -> Option<&'a AgentChatAgentContent> {
    content
        .namespace::<AgentChatSettingsContent>()?
        .agents
        .as_ref()?
        .get(key)
}

fn update_agent_content(
    content: &mut SettingsContent,
    key: &str,
    update: impl FnOnce(&mut AgentChatAgentContent),
) {
    let agents = content
        .namespace_mut::<AgentChatSettingsContent>()
        .agents
        .get_or_insert_default();
    let agent = agents.entry(key.to_string()).or_default();
    update(agent);
    if agent.is_empty() {
        agents.remove(key);
    }
}

fn pick_shown<const AGENT: usize>(content: &SettingsContent) -> Option<&bool> {
    agent_content(content, declaration(AGENT)?.key)?.shown()
}

fn write_shown<const AGENT: usize>(content: &mut SettingsContent, value: Option<bool>, _: &App) {
    let Some(declaration) = declaration(AGENT) else {
        return;
    };
    update_agent_content(content, declaration.key, |agent| agent.set_shown(value));
    keep_one_agent_shown(content, declaration.key);
}

/// Hiding the last shown agent would leave nothing to chat with, so that agent stays shown.
fn keep_one_agent_shown(content: &mut SettingsContent, changed_key: &str) {
    let all_hidden = declarations().iter().all(|declaration| {
        agent_content(content, declaration.key).and_then(AgentChatAgentContent::shown)
            == Some(&false)
    });
    if all_hidden {
        update_agent_content(content, changed_key, |agent| agent.set_shown(None));
    }
}

fn pick_permission<const AGENT: usize>(
    content: &SettingsContent,
) -> Option<&AgentPermissionDefault> {
    content
        .namespace::<AgentChatSettingsContent>()?
        .agent_default_permission(declaration(AGENT)?.key)
}

fn write_permission<const AGENT: usize>(
    content: &mut SettingsContent,
    value: Option<AgentPermissionDefault>,
    _: &App,
) {
    let Some(declaration) = declaration(AGENT) else {
        return;
    };
    // A value left at the earlier location would come back once this one is reset.
    let namespace = content.namespace_mut::<AgentChatSettingsContent>();
    if let Some(earlier) = namespace.default_permission.as_mut() {
        earlier.remove(declaration.key);
        if earlier.is_empty() {
            namespace.default_permission = None;
        }
    }
    update_agent_content(content, declaration.key, |agent| {
        agent.settings_mut().default_permission = value;
    });
}

fn pick_option<const AGENT: usize, const OPTION: usize>(
    content: &SettingsContent,
) -> Option<&bool> {
    let declaration = declaration(AGENT)?;
    let option = declaration.options.get(OPTION)?;
    match content
        .namespace::<AgentChatSettingsContent>()?
        .agent_option(declaration, option.key)?
    {
        Value::Bool(value) => Some(value),
        _ => None,
    }
}

fn write_option<const AGENT: usize, const OPTION: usize>(
    content: &mut SettingsContent,
    value: Option<bool>,
    _: &App,
) {
    let Some(declaration) = declaration(AGENT) else {
        return;
    };
    let Some(option) = declaration.options.get(OPTION) else {
        return;
    };
    if declaration.earlier_top_level_options.contains(&option.key) {
        content
            .namespace_mut::<AgentChatSettingsContent>()
            .earlier_agent_options
            .0
            .remove(option.key);
    }
    update_agent_content(content, declaration.key, |agent| {
        let options = &mut agent.settings_mut().options.0;
        match value {
            Some(value) => {
                options.insert(option.key.to_string(), Value::Bool(value));
            }
            None => {
                options.remove(option.key);
            }
        }
    });
}

macro_rules! per_agent {
    ($function:ident, $type:ty) => {
        [
            $function::<0> as $type,
            $function::<1>,
            $function::<2>,
            $function::<3>,
            $function::<4>,
            $function::<5>,
            $function::<6>,
            $function::<7>,
        ]
    };
}

macro_rules! per_agent_option {
    ($function:ident, $type:ty) => {
        [
            [$function::<0, 0> as $type, $function::<0, 1>],
            [$function::<1, 0>, $function::<1, 1>],
            [$function::<2, 0>, $function::<2, 1>],
            [$function::<3, 0>, $function::<3, 1>],
            [$function::<4, 0>, $function::<4, 1>],
            [$function::<5, 0>, $function::<5, 1>],
            [$function::<6, 0>, $function::<6, 1>],
            [$function::<7, 0>, $function::<7, 1>],
        ]
    };
}

const SHOWN_PICKS: [Pick<bool>; MAX_AGENTS] = per_agent!(pick_shown, Pick<bool>);
const SHOWN_WRITES: [Write<bool>; MAX_AGENTS] = per_agent!(write_shown, Write<bool>);
const PERMISSION_PICKS: [Pick<AgentPermissionDefault>; MAX_AGENTS] =
    per_agent!(pick_permission, Pick<AgentPermissionDefault>);
const PERMISSION_WRITES: [Write<AgentPermissionDefault>; MAX_AGENTS] =
    per_agent!(write_permission, Write<AgentPermissionDefault>);
const OPTION_PICKS: [[Pick<bool>; MAX_OPTIONS]; MAX_AGENTS] =
    per_agent_option!(pick_option, Pick<bool>);
const OPTION_WRITES: [[Write<bool>; MAX_OPTIONS]; MAX_AGENTS] =
    per_agent_option!(write_option, Write<bool>);

fn shown_declarations() -> impl Iterator<Item = (usize, &'static AgentSettingsDeclaration)> {
    declarations().iter().copied().enumerate().take(MAX_AGENTS)
}

pub(crate) fn permission_items() -> Vec<SettingsPageItem> {
    shown_declarations()
        .filter_map(|(index, declaration)| {
            Some(SettingsPageItem::SettingItem(SettingItem {
                title: declaration.permission_title,
                description: declaration.permission_description,
                field: Box::new(SettingField {
                    json_path: Some(paths().get(index)?.permission),
                    pick: *PERMISSION_PICKS.get(index)?,
                    write: *PERMISSION_WRITES.get(index)?,
                }),
                metadata: Some(Box::new(SettingsFieldMetadata {
                    should_do_titlecase: Some(false),
                    ..Default::default()
                })),
                files: USER,
            }))
        })
        .collect()
}

pub(crate) fn option_items() -> Vec<SettingsPageItem> {
    shown_declarations()
        .flat_map(|(index, declaration)| {
            declaration
                .options
                .iter()
                .enumerate()
                .take(MAX_OPTIONS)
                .filter_map(move |(option_index, option)| {
                    Some(SettingsPageItem::SettingItem(SettingItem {
                        title: option.title,
                        description: option.description,
                        field: Box::new(SettingField {
                            json_path: Some(*paths().get(index)?.options.get(option_index)?),
                            pick: *OPTION_PICKS.get(index)?.get(option_index)?,
                            write: *OPTION_WRITES.get(index)?.get(option_index)?,
                        }),
                        metadata: None,
                        files: USER,
                    }))
                })
        })
        .collect()
}

pub(crate) fn shown_items() -> Vec<SettingsPageItem> {
    shown_declarations()
        .filter_map(|(index, declaration)| {
            Some(SettingsPageItem::SettingItem(SettingItem {
                title: declaration.display_name,
                description: declaration.show_description,
                field: Box::new(SettingField {
                    json_path: Some(paths().get(index)?.shown),
                    pick: *SHOWN_PICKS.get(index)?,
                    write: *SHOWN_WRITES.get(index)?,
                }),
                metadata: None,
                files: USER,
            }))
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Allowlist {
    project: Option<std::path::PathBuf>,
    pending: Option<Task<()>>,
    rules: Vec<agent_permissions::allowlist::SavedRule>,
    error: Option<String>,
}

impl crate::SettingsWindow {
    pub(super) fn allowlist_roots(&self, cx: &App) -> Vec<std::path::PathBuf> {
        let Some(window) = self
            .original_window
            .as_ref()
            .and_then(|window| window.read(cx).ok())
        else {
            return Vec::new();
        };
        let project = window.workspace().read(cx).project().read(cx);
        if !project.is_local() {
            return Vec::new();
        }
        project
            .visible_worktrees(cx)
            .map(|tree| tree.read(cx).abs_path().to_path_buf())
            .collect()
    }

    fn update_allowlist(
        &mut self,
        root: std::path::PathBuf,
        revoke: Option<agent_permissions::allowlist::SavedRule>,
        cx: &mut Context<Self>,
    ) {
        if self.allowlist.pending.is_some() || !self.allowlist_roots(cx).contains(&root) {
            return;
        }
        self.allowlist.project = Some(root.clone());
        self.allowlist.rules.clear();
        self.allowlist.error = None;
        let task = cx.background_spawn(async move {
            let database = agent_permissions::allowlist::database_path(paths::data_dir());
            agent_permissions::allowlist::project_rules(&root, &database, revoke.as_ref())
        });
        self.allowlist.pending = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.allowlist.pending = None;
                match result {
                    Ok(rules) => this.allowlist.rules = rules,
                    Err(error) => {
                        this.allowlist.error =
                            Some(format!("Could not update command permissions. {error}"))
                    }
                }
                cx.notify();
            }) {
                log::debug!("Settings closed while updating command permissions: {error}");
            }
        }));
        cx.notify();
    }

    pub(super) fn render_allowlist(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let roots = self.allowlist_roots(cx);
        let pending = self.allowlist.pending.is_some();
        let mut content = v_flex()
            .gap_2()
            .child(Label::new("Agent Command Allowlist"))
            .child(
                Label::new("Review command prefixes allowed without asking in each project.")
                    .color(Color::Muted),
            )
            .when(roots.is_empty(), |this| {
                this.child(
                    Label::new("Open a local project to manage command permissions.")
                        .color(Color::Muted),
                )
            });
        for (index, root) in roots.into_iter().enumerate() {
            let current = self.allowlist.project.as_ref() == Some(&root);
            let project = root.clone();
            content = content.child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(Label::new(root.display().to_string()).truncate())
                    .child(
                        Button::new(
                            ("show-allowlist", index),
                            if current { "Refresh" } else { "Show rules" },
                        )
                        .disabled(pending)
                        .tab_index(0_isize)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_allowlist(project.clone(), None, cx)
                        })),
                    ),
            );
            if !current {
                continue;
            }
            if pending {
                content =
                    content.child(Label::new("Updating command permissions…").color(Color::Muted));
            } else if let Some(error) = &self.allowlist.error {
                content = content.child(Label::new(error.clone()).color(Color::Error));
            } else if self.allowlist.rules.is_empty() {
                content = content.child(
                    Label::new("No commands are allowed automatically.").color(Color::Muted),
                );
            } else {
                for (index, rule) in self.allowlist.rules.iter().cloned().enumerate() {
                    let project = root.clone();
                    content = content.child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(Label::new(rule.label()))
                            .child(
                                Button::new(("revoke-command", index), "Revoke")
                                    .tab_index(0_isize)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_allowlist(
                                            project.clone(),
                                            Some(rule.clone()),
                                            cx,
                                        )
                                    })),
                            ),
                    );
                }
            }
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn availability_keeps_registration_and_executable_evidence_separate(
        cx: &mut gpui::TestAppContext,
    ) {
        fn fake_check(id: &str, _: &mut App) -> Task<AgentCheckReport> {
            Task::ready(match id {
                "has-cli" => AgentCheckReport {
                    availability: AgentAvailability::ExecutableFound,
                    executable_path: Some("/usr/local/bin/has-cli".into()),
                    binary_version: Some("1.2.3".into()),
                },
                "missing-cli" => AgentCheckReport {
                    availability: AgentAvailability::MissingExecutable,
                    executable_path: None,
                    binary_version: None,
                },
                _ => AgentCheckReport {
                    availability: AgentAvailability::NotVerified,
                    executable_path: None,
                    binary_version: None,
                },
            })
        }

        let registered = vec![
            AgentProviderMetadata {
                id: "has-cli".into(),
                display_name: "Installed fixture".into(),
                icon: None,
                brand_rgb: Some(0xD97757),
                install_hint: None,
                install_command: None,
            },
            AgentProviderMetadata {
                id: "missing-cli".into(),
                display_name: "Missing fixture".into(),
                icon: None,
                brand_rgb: None,
                install_hint: Some("Install fixture".into()),
                install_command: Some("npm install -g fixture".into()),
            },
        ];
        cx.update(|cx| {
            set_agent_providers(registered, fake_check, cx);
            assert!(cx.global::<AgentProviders>().results.is_empty());
            AgentProviders::check("unregistered".into(), cx);
            assert!(cx.global::<AgentProviders>().pending.is_empty());
            AgentProviders::check("has-cli".into(), cx);
            AgentProviders::check("missing-cli".into(), cx);
            assert_eq!(cx.global::<AgentProviders>().pending.len(), 2);
        });
        cx.executor().run_until_parked();
        cx.update(|cx| {
            let results = &cx.global::<AgentProviders>().results;
            assert_eq!(
                results.get("has-cli").map(|report| report.availability),
                Some(AgentAvailability::ExecutableFound)
            );
            assert_eq!(
                results
                    .get("has-cli")
                    .and_then(|report| report.binary_version.as_ref()),
                Some(&SharedString::from("1.2.3"))
            );
            assert_eq!(
                results.get("missing-cli").map(|report| report.availability),
                Some(AgentAvailability::MissingExecutable)
            );
            assert!(!results.contains_key("unregistered"));

            set_agent_providers(vec![], fake_check, cx);
            assert!(cx.global::<AgentProviders>().results.is_empty());
        });
    }

    #[gpui::test]
    fn provider_selection_defaults_and_updates_safely(cx: &mut gpui::TestAppContext) {
        fn noop_check(_: &str, _: &mut App) -> Task<AgentCheckReport> {
            Task::ready(AgentCheckReport {
                availability: AgentAvailability::NotVerified,
                executable_path: None,
                binary_version: None,
            })
        }

        let registered = vec![
            AgentProviderMetadata {
                id: "claude-code".into(),
                display_name: "Claude Code".into(),
                icon: Some(IconName::AgentClaude),
                brand_rgb: Some(0xD97757),
                install_hint: None,
                install_command: None,
            },
            AgentProviderMetadata {
                id: "codex".into(),
                display_name: "Codex".into(),
                icon: Some(IconName::AgentCodex),
                brand_rgb: Some(0x10A37F),
                install_hint: None,
                install_command: None,
            },
        ];

        cx.update(|cx| {
            set_agent_providers(registered, noop_check, cx);
            assert_eq!(
                cx.global::<AgentProviders>()
                    .selected_provider()
                    .map(|provider| provider.id.as_ref()),
                Some("claude-code")
            );

            AgentProviders::select("codex".into(), cx);
            assert_eq!(
                cx.global::<AgentProviders>()
                    .selected_provider()
                    .map(|provider| provider.id.as_ref()),
                Some("codex")
            );

            AgentProviders::select("unknown".into(), cx);
            assert_eq!(
                cx.global::<AgentProviders>()
                    .selected_provider()
                    .map(|provider| provider.id.as_ref()),
                Some("codex")
            );
        });
    }

    #[test]
    fn formats_subtitles_and_truthful_status_labels() {
        let found_report = AgentCheckReport {
            availability: AgentAvailability::ExecutableFound,
            executable_path: Some("/Users/someone/.local/share/mise/shims/claude".into()),
            binary_version: Some("2.1.0".into()),
        };
        assert_eq!(
            format_selector_status(Some(&found_report), false),
            "2.1.0 · CLI found"
        );

        assert_eq!(
            status_pill_spec(Some(AgentAvailability::ExecutableFound), false),
            (StatusTone::Success, "CLI found".into())
        );
        assert_eq!(
            status_pill_spec(Some(AgentAvailability::NotVerified), false),
            (StatusTone::Warning, "Sign-in unverified".into())
        );
        assert_eq!(
            status_pill_spec(Some(AgentAvailability::MissingExecutable), false),
            (StatusTone::Error, "Not installed".into())
        );
        assert_eq!(
            status_pill_spec(None, false),
            (StatusTone::Muted, "Not checked".into())
        );
        assert_eq!(
            status_pill_spec(None, true),
            (StatusTone::Muted, "Checking…".into())
        );
        assert!(
            !availability_text(Some(AgentAvailability::ExecutableFound), false)
                .contains("Signed in")
        );
    }
}
