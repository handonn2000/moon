use std::{
    any::TypeId,
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Action as _, AnyElement, App, BoxShadow, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Global, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement, Pixels, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, WeakEntity, Window, WindowId, div, px, relative,
};
use moon_actions::{
    agent::{AllowOnce, Deny, FocusToolRow},
    workspace::ToggleNotificationCenter,
};
pub use moon_notify;
use moon_notify::{
    HubEvent, Notice, NoticeActionStyle, NoticeFilter, NoticeGroup, NoticeId, NoticeKind,
    NoticeSource, NoticeTarget, NotificationHub, RouteContext,
};
use theme::ActiveTheme;
use ui::{
    AgentAvatar, AgentAvatarSize, AgentAvatarState, Button, ButtonSize, ButtonStyle, FluentBuilder,
    Icon, IconButton, IconName, IconSize, Label, LabelSize, MoonDuration, MoonEasing, PhaseLoader,
    PhaseLoaderMode, PhaseLoaderVariant, StatusGlyph, StatusGlyphKind, Tooltip, WithScrollbar,
    h_flex, prelude::*, v_flex,
};

use crate::{
    ItemHandle, StatusItemView,
    moon_frame::{self, TOAST_MARGIN, TOAST_WIDTH},
    status_bar::HideStatusItem,
};

/// Canonical toast corner radius (`radius.xl`, 07 §7).
pub const TOAST_RADIUS: Pixels = px(14.0);
/// Vertical spacing between stacked toasts (07 §7).
pub const TOAST_STACK_GAP: Pixels = px(8.0);
/// Minimum height of a single toast card (04 C.12.1).
pub const TOAST_MIN_HEIGHT: Pixels = px(48.0);
/// Enter translation distance in pixels (`+12px -> 0`, 07 §7).
pub const TOAST_ENTER_OFFSET: Pixels = px(12.0);
/// Exit translation distance in pixels (`0 -> +8px`, 07 §7).
pub const TOAST_EXIT_OFFSET: Pixels = px(8.0);
/// Notification center popover width (04 C.12.2).
pub const NOTIFICATION_CENTER_WIDTH: Pixels = px(400.0);
/// Notification center maximum height (04 C.12.2).
pub const NOTIFICATION_CENTER_MAX_HEIGHT: Pixels = px(560.0);
/// Minimum height of a Notification center list row (04 C.12.2).
pub const NOTIFICATION_ROW_MIN_HEIGHT: Pixels = px(56.0);

/// Sampled Tide motion state for toast enter/exit transitions (07 §7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastMotionSample {
    pub translate_y: Pixels,
    pub opacity: f32,
}

/// Samples toast enter motion: `+12px -> 0` + fade in `240ms` (`moon-ease`), or `120ms`
/// opacity-only crossfade when Reduce Motion is enabled. Returns `None` once complete.
pub fn sample_toast_enter(elapsed: Duration, reduce_motion: bool) -> Option<ToastMotionSample> {
    let duration = if reduce_motion {
        MoonDuration::REDUCED_CROSSFADE
    } else {
        MoonDuration::SMOOTH
    };
    if elapsed >= duration || duration.is_zero() {
        return None;
    }
    let raw_t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    if reduce_motion {
        Some(ToastMotionSample {
            translate_y: Pixels::ZERO,
            opacity: raw_t,
        })
    } else {
        let eased = MoonEasing::MoonEase.curve()(raw_t).clamp(0.0, 1.0);
        let offset: f32 = TOAST_ENTER_OFFSET.into();
        Some(ToastMotionSample {
            translate_y: px(offset * (1.0 - eased)),
            opacity: eased,
        })
    }
}

/// Samples toast exit motion: `0 -> +8px` + fade out `160ms` (`moonset`), or `120ms`
/// opacity-only crossfade when Reduce Motion is enabled. Returns `None` once complete.
pub fn sample_toast_exit(elapsed: Duration, reduce_motion: bool) -> Option<ToastMotionSample> {
    let duration = if reduce_motion {
        MoonDuration::REDUCED_CROSSFADE
    } else {
        MoonDuration::SWIFT
    };
    if elapsed >= duration || duration.is_zero() {
        return None;
    }
    let raw_t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    if reduce_motion {
        Some(ToastMotionSample {
            translate_y: Pixels::ZERO,
            opacity: (1.0 - raw_t).clamp(0.0, 1.0),
        })
    } else {
        let eased = MoonEasing::Moonset.curve()(raw_t).clamp(0.0, 1.0);
        let offset: f32 = TOAST_EXIT_OFFSET.into();
        Some(ToastMotionSample {
            translate_y: px(offset * eased),
            opacity: (1.0 - eased).clamp(0.0, 1.0),
        })
    }
}

/// Returns the canonical GPUI key context string for a toast card (03 §5.2, 07 §2).
pub fn toast_key_context(kind: NoticeKind) -> &'static str {
    if kind == NoticeKind::AgentNeedsYou {
        "Toast approval"
    } else {
        "Toast"
    }
}

/// Returns the AccessKit ARIA role for a toast (assertive Alert vs polite Status, 04 C.12.1).
pub fn toast_aria_role(kind: NoticeKind) -> Role {
    if kind.requires_attention() {
        Role::Alert
    } else {
        Role::Status
    }
}

/// Maps a [`NoticeActionStyle`] onto the canonical Moon [`ButtonStyle`] (07 §1.1).
pub fn button_style_for_notice_action(style: NoticeActionStyle) -> ButtonStyle {
    match style {
        NoticeActionStyle::PrimaryHuman => ButtonStyle::PrimaryHuman,
        NoticeActionStyle::Secondary => ButtonStyle::Secondary,
        NoticeActionStyle::Ghost => ButtonStyle::Subtle,
        NoticeActionStyle::DangerGhost => ButtonStyle::Danger,
        _ => ButtonStyle::Secondary,
    }
}

// ---------------------------------------------------------------------------
// Global initialization & workspace_spi bridge
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ToastStackWindows {
    stacks: HashMap<WindowId, WeakEntity<ToastStack>>,
}

struct ToastStackRegistry {
    entries: Rc<RefCell<ToastStackWindows>>,
    _overlay_subscription: Subscription,
}

impl Global for ToastStackRegistry {}

/// Initializes [`moon_notify`] and registers [`ToastStack`] as the workspace toast overlay.
pub fn init(cx: &mut App) {
    moon_notify::init(cx);
    if cx.has_global::<ToastStackRegistry>() {
        return;
    }

    let entries = Rc::new(RefCell::new(ToastStackWindows::default()));
    let entries_for_factory = entries.clone();
    let overlay_subscription = moon_frame::register_toast_overlay(cx, move |window, cx| {
        let hub = moon_notify::ensure_global_hub(cx);
        let window_id = window.window_handle().window_id();
        let view = cx.new(|cx| ToastStack::new(hub, window, cx));
        entries_for_factory
            .borrow_mut()
            .stacks
            .insert(window_id, view.downgrade());
        view.into()
    });
    cx.set_global(ToastStackRegistry {
        entries,
        _overlay_subscription: overlay_subscription,
    });
}

/// Returns the global [`NotificationHub`], creating it if needed.
pub fn notification_hub(cx: &mut App) -> Entity<NotificationHub> {
    moon_notify::ensure_global_hub(cx)
}

/// Returns the global [`NotificationHub`] if already initialized.
pub fn try_notification_hub(cx: &App) -> Option<Entity<NotificationHub>> {
    moon_notify::try_global_hub(cx)
}

/// Computes a default [`RouteContext`] from the current application window state.
pub fn current_route_context(cx: &App) -> RouteContext {
    let app_focused = cx.active_window().is_some();
    let orbit_visible = !moon_frame::toast_anchors(cx).is_empty();
    RouteContext {
        app_focused,
        orbit_visible,
        session_visible: false,
        run_duration: None,
    }
}

/// Posts a [`Notice`] to the global [`NotificationHub`] using the current route context.
pub fn post_notice(cx: &mut App, notice: Notice) -> NoticeId {
    if crate::night_mode::wants_hold(cx, &notice) {
        return crate::night_mode::hold(cx, notice);
    }
    let ctx = current_route_context(cx);
    post_notice_with_context(cx, notice, ctx)
}

/// Posts a [`Notice`] to the global [`NotificationHub`] with an explicit [`RouteContext`].
pub fn post_notice_with_context(cx: &mut App, notice: Notice, ctx: RouteContext) -> NoticeId {
    let hub = moon_notify::ensure_global_hub(cx);
    hub.update(cx, |hub, cx| hub.post(notice, ctx, cx))
}

/// Retracts a notice by ID from the global [`NotificationHub`] (visible stack and history).
pub fn retract_notice(cx: &mut App, id: NoticeId) {
    if crate::night_mode::retract_held(cx, id) {
        return;
    }
    if let Some(hub) = moon_notify::try_global_hub(cx) {
        hub.update(cx, |hub, cx| hub.retract(id, cx));
    }
}

/// Returns a focus handle for F6 region navigation when the window currently has visible toasts.
pub fn focusable_toast_handle(window: &Window, cx: &App) -> Option<FocusHandle> {
    let registry = cx.try_global::<ToastStackRegistry>()?;
    let window_id = window.window_handle().window_id();
    let weak = registry.entries.borrow().stacks.get(&window_id)?.clone();
    let stack = weak.upgrade()?;
    stack.read(cx).focusable_handle(cx)
}

// ---------------------------------------------------------------------------
// Shared visual rendering helpers
// ---------------------------------------------------------------------------

fn elevated_card_shadows(cx: &App) -> Vec<BoxShadow> {
    // Toast cards use elev-3 + directional rim (Toast README / V-CMP-04).
    ui::moon_elevated_shadows(ui::MoonElevationLevel::E3, cx)
}

fn render_notice_icon(id: NoticeId, notice: &Notice, cx: &App) -> AnyElement {
    match notice.kind {
        NoticeKind::Info => StatusGlyph::new(StatusGlyphKind::NewMoon)
            .size(px(16.0))
            .color(cx.theme().status().info)
            .into_any_element(),
        NoticeKind::Success => StatusGlyph::new(StatusGlyphKind::Success)
            .size(px(16.0))
            .into_any_element(),
        NoticeKind::Warning => StatusGlyph::new(StatusGlyphKind::WarningTriangle)
            .size(px(16.0))
            .into_any_element(),
        NoticeKind::Error => StatusGlyph::new(StatusGlyphKind::Error)
            .size(px(16.0))
            .into_any_element(),
        NoticeKind::Progress { fraction } => {
            let mode = match fraction {
                Some(progress) => PhaseLoaderMode::Determinate(progress),
                None => PhaseLoaderMode::Indeterminate,
            };
            let variant = if notice.is_agent_notice() {
                PhaseLoaderVariant::Agent
            } else {
                PhaseLoaderVariant::Human
            };
            PhaseLoader::new(("notice-progress", id.0))
                .size(px(16.0))
                .mode(mode)
                .variant(variant)
                .into_any_element()
        }
        NoticeKind::AgentDone | NoticeKind::AgentNeedsYou | NoticeKind::AgentError => {
            let state = match notice.kind {
                NoticeKind::AgentDone => AgentAvatarState::Done,
                NoticeKind::AgentNeedsYou => AgentAvatarState::NeedsYou,
                NoticeKind::AgentError => AgentAvatarState::Error,
                _ => AgentAvatarState::Idle,
            };
            let (display, icon) = match &notice.source {
                NoticeSource::Provider { display, icon, .. } => (display.clone(), Some(*icon)),
                _ => (SharedString::new_static("Agent"), None),
            };
            AgentAvatar::new(("notice-avatar", id.0), display)
                .provider_icon(icon)
                .size(AgentAvatarSize::List20)
                .state(state)
                .into_any_element()
        }
        _ => Icon::new(IconName::Info)
            .size(IconSize::Small)
            .into_any_element(),
    }
}

fn notice_source_label(source: &NoticeSource) -> SharedString {
    match source {
        NoticeSource::Moon => ui_text::text!("Moon"),
        NoticeSource::Provider { display, .. } => display.clone(),
        NoticeSource::Lsp { name } => name.clone(),
        NoticeSource::Update => ui_text::text!("Update"),
        NoticeSource::Git => ui_text::text!("Git"),
        _ => ui_text::text!("System"),
    }
}

fn format_relative_age(elapsed: Duration) -> SharedString {
    let seconds = elapsed.as_secs();
    if seconds < 45 {
        ui_text::text!("Just now")
    } else if seconds < 3600 {
        let minutes = (seconds / 60).max(1);
        SharedString::from(format!("{minutes}m ago"))
    } else {
        let hours = seconds / 3600;
        SharedString::from(format!("{hours}h ago"))
    }
}

fn dispatch_notice_target(target: &NoticeTarget, window: &mut Window, cx: &mut App) {
    match target {
        NoticeTarget::Session {
            session_id,
            tool_use_id,
        } => {
            window.dispatch_action(
                Box::new(FocusToolRow {
                    session_id: session_id.to_string(),
                    tool_use_id: tool_use_id
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                }),
                cx,
            );
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// ToastStack (07 §7, 04 C.12.1, BR-25, BR-26, AC-08.2, Q15)
// ---------------------------------------------------------------------------

struct ExitingToast {
    id: NoticeId,
    title: SharedString,
    body: Option<SharedString>,
    is_agent: bool,
    started_at: Instant,
    _cleanup_task: Task<()>,
}

pub struct ToastStack {
    hub: Entity<NotificationHub>,
    focus_handle: FocusHandle,
    toast_focus_handles: HashMap<NoticeId, FocusHandle>,
    hovered: bool,
    focused: bool,
    window_active: bool,
    entered_at: HashMap<NoticeId, Instant>,
    exiting: Vec<ExitingToast>,
    _subscriptions: Vec<Subscription>,
}

impl ToastStack {
    pub fn new(hub: Entity<NotificationHub>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let window_active = window.is_window_active();
        let now = cx.background_executor().now();

        let mut entered_at = HashMap::new();
        let mut toast_focus_handles = HashMap::new();
        for id in hub.read(cx).visible_ids() {
            entered_at.insert(id, now);
            toast_focus_handles.insert(id, cx.focus_handle());
        }

        let hub_event_sub = cx.subscribe_in(&hub, window, Self::handle_hub_event);
        let hub_observe_sub = cx.observe(&hub, |this, _, cx| {
            this.sync_visible_handles(cx);
            cx.notify();
        });
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            this.set_window_active(window.is_window_active(), cx);
        });
        let focus_in_sub = cx.on_focus_in(&focus_handle, window, |this, _, cx| {
            this.set_focused(true, cx);
        });
        let focus_out_sub = cx.on_focus_out(&focus_handle, window, |this, _, _, cx| {
            this.set_focused(false, cx);
        });

        let stack = Self {
            hub,
            focus_handle,
            toast_focus_handles,
            hovered: false,
            focused: false,
            window_active,
            entered_at,
            exiting: Vec::new(),
            _subscriptions: vec![
                hub_event_sub,
                hub_observe_sub,
                activation_sub,
                focus_in_sub,
                focus_out_sub,
            ],
        };
        stack.sync_pause_state(cx);
        stack
    }

    pub fn hub(&self) -> &Entity<NotificationHub> {
        &self.hub
    }

    pub fn focusable_handle(&self, cx: &App) -> Option<FocusHandle> {
        let newest = self.hub.read(cx).visible_ids().last().copied()?;
        self.toast_focus_handles
            .get(&newest)
            .cloned()
            .or_else(|| Some(self.focus_handle.clone()))
    }

    pub fn focus_handle_for(&self, id: NoticeId) -> Option<FocusHandle> {
        self.toast_focus_handles.get(&id).cloned()
    }

    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.hovered != hovered {
            self.hovered = hovered;
            self.sync_pause_state(cx);
            cx.notify();
        }
    }

    pub fn set_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.focused != focused {
            self.focused = focused;
            self.sync_pause_state(cx);
            cx.notify();
        }
    }

    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active != active {
            self.window_active = active;
            self.sync_pause_state(cx);
            cx.notify();
        }
    }

    fn sync_pause_state(&self, cx: &mut Context<Self>) {
        let should_pause = self.hovered || self.focused || !self.window_active;
        self.hub
            .update(cx, |hub, cx| hub.pause_timers(should_pause, cx));
    }

    fn sync_visible_handles(&mut self, cx: &mut Context<Self>) {
        let visible_ids = self.hub.read(cx).visible_ids();
        let now = cx.background_executor().now();
        self.toast_focus_handles
            .retain(|id, _| visible_ids.contains(id));
        self.entered_at.retain(|id, _| visible_ids.contains(id));
        for id in visible_ids {
            self.toast_focus_handles
                .entry(id)
                .or_insert_with(|| cx.focus_handle());
            self.entered_at.entry(id).or_insert(now);
        }
    }

    fn handle_hub_event(
        &mut self,
        hub: &Entity<NotificationHub>,
        event: &HubEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        match *event {
            HubEvent::Shown { id, .. } => {
                self.entered_at.insert(id, now);
                self.toast_focus_handles
                    .entry(id)
                    .or_insert_with(|| cx.focus_handle());
                self.exiting.retain(|item| item.id != id);
                cx.notify();
            }
            HubEvent::Hidden(id) | HubEvent::MovedToCenter(id) => {
                self.entered_at.remove(&id);
                if let Some(stored) = hub.read(cx).notice(id) {
                    let duration = if cx.reduce_motion() {
                        MoonDuration::REDUCED_CROSSFADE
                    } else {
                        MoonDuration::SWIFT
                    };
                    let cleanup_task = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(duration).await;
                        let _ = this.update(cx, |stack, cx| {
                            stack.exiting.retain(|item| item.id != id);
                            cx.notify();
                        });
                    });
                    self.exiting.retain(|item| item.id != id);
                    self.exiting.push(ExitingToast {
                        id,
                        title: stored.notice.title.clone(),
                        body: stored.notice.body.clone(),
                        is_agent: stored.notice.is_agent_notice(),
                        started_at: now,
                        _cleanup_task: cleanup_task,
                    });
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn dismiss_notice(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.dismiss(id, cx));
    }

    fn trigger_approval_action(
        &mut self,
        id: NoticeId,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action_to_dispatch = self.hub.read(cx).notice(id).and_then(|stored| {
            let matching_type = if allow {
                TypeId::of::<AllowOnce>()
            } else {
                TypeId::of::<Deny>()
            };
            let preferred_style = if allow {
                NoticeActionStyle::PrimaryHuman
            } else {
                NoticeActionStyle::DangerGhost
            };
            stored
                .notice
                .actions
                .iter()
                .find(|entry| entry.action.type_id() == matching_type)
                .or_else(|| {
                    stored
                        .notice
                        .actions
                        .iter()
                        .find(|entry| entry.style == preferred_style)
                })
                .map(|entry| (entry.action.type_id(), entry.action.boxed_clone()))
        });

        self.dismiss_notice(id, cx);
        if let Some((action_type, action)) = action_to_dispatch {
            let is_same_approval_action =
                action_type == TypeId::of::<AllowOnce>() || action_type == TypeId::of::<Deny>();
            if is_same_approval_action {
                cx.propagate();
            } else {
                window.dispatch_action(action, cx);
            }
        } else {
            cx.propagate();
        }
    }

    fn render_toast_card(
        &self,
        id: NoticeId,
        timer_progress: Option<f32>,
        motion: Option<ToastMotionSample>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let moon = theme.moon().clone();
        let moon_tokens = theme.moon_tokens().clone();
        let colors = theme.colors().clone();
        let high_contrast = moon_tokens.high_contrast;
        let border_color = if high_contrast {
            moon.border_control
        } else {
            colors.border
        };
        let shadows = elevated_card_shadows(cx);

        let (title, body, kind, is_agent, target, icon_el, raw_actions) = {
            let hub = self.hub.read(cx);
            let stored = hub.notice(id)?;
            let notice = &stored.notice;
            let raw_actions: Vec<_> = notice
                .actions
                .iter()
                .take(2)
                .map(|entry| (entry.label.clone(), entry.action.boxed_clone(), entry.style))
                .collect();
            (
                notice.title.clone(),
                notice.body.clone(),
                notice.kind,
                notice.is_agent_notice(),
                notice.target.clone(),
                render_notice_icon(id, notice, cx),
                raw_actions,
            )
        };

        let key_ctx = toast_key_context(kind);
        let role = toast_aria_role(kind);
        let aria_label: SharedString = match &body {
            Some(body) => format!("{title}: {body}").into(),
            None => title.clone(),
        };
        let focus_handle = self
            .toast_focus_handles
            .get(&id)
            .cloned()
            .unwrap_or_else(|| self.focus_handle.clone());
        let action_buttons: Vec<AnyElement> = raw_actions
            .into_iter()
            .enumerate()
            .map(|(index, (label, action_box, style))| {
                let button_style = button_style_for_notice_action(style);
                Button::new(("toast-action", id.0 * 10 + index as u64), label)
                    .style(button_style)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dismiss_notice(id, cx);
                        window.dispatch_action(action_box.boxed_clone(), cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element()
            })
            .collect();

        let (translate_y, opacity) = match motion {
            Some(sample) => {
                window.request_animation_frame();
                (sample.translate_y, sample.opacity)
            }
            None => (Pixels::ZERO, 1.0),
        };

        let mut card = v_flex()
            .id(("moon-toast-card", id.0))
            .occlude()
            .w(TOAST_WIDTH)
            .min_h(TOAST_MIN_HEIGHT)
            .relative()
            .top(translate_y)
            .opacity(opacity)
            .rounded(TOAST_RADIUS)
            .bg(moon.surface_elevated)
            .border(moon_tokens.border_width)
            .border_color(border_color)
            .when(!shadows.is_empty(), |this| this.shadow(shadows))
            .overflow_hidden()
            .role(role)
            .aria_label(aria_label)
            .key_context(key_ctx)
            .track_focus(&focus_handle)
            .on_action(cx.listener(move |this, _: &menu::Cancel, _window, cx| {
                this.dismiss_notice(id, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, _window, cx| {
                    this.dismiss_notice(id, cx);
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(target) = &target {
                    dispatch_notice_target(target, window, cx);
                    this.dismiss_notice(id, cx);
                }
                cx.stop_propagation();
            }));

        if kind == NoticeKind::AgentNeedsYou {
            card = card
                .on_action(cx.listener(move |this, _: &AllowOnce, window, cx| {
                    this.trigger_approval_action(id, true, window, cx);
                }))
                .on_action(cx.listener(move |this, _: &Deny, window, cx| {
                    this.trigger_approval_action(id, false, window, cx);
                }));
        }

        let content = h_flex()
            .w_full()
            .items_start()
            .gap(px(10.0))
            .px(px(14.0))
            .py(px(12.0))
            .child(div().pt(px(1.0)).child(icon_el))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Custom(rems_from_px(13.0_f32)))
                            .weight(FontWeight::SEMIBOLD)
                            .color(Color::Default),
                    )
                    .when_some(body, |this, body| {
                        let long_cli =
                            kind == NoticeKind::AgentNeedsYou && body.chars().count() >= 80;
                        this.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(12.0))
                                .text_color(colors.text_muted)
                                .line_clamp(2)
                                .child(body),
                        )
                        .when(long_cli, |this| {
                            this.child(
                                Label::new("Click to view full command in Orbit")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                    })
                    .when(!action_buttons.is_empty(), |this| {
                        this.child(h_flex().pt(px(4.0)).gap(px(6.0)).children(action_buttons))
                    }),
            )
            .child(
                IconButton::new(("toast-dismiss", id.0), IconName::Close)
                    .icon_size(IconSize::XSmall)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.dismiss_notice(id, cx);
                        cx.stop_propagation();
                    })),
            );

        Some(
            card.child(
                h_flex()
                    .w_full()
                    .when(is_agent, |this| {
                        this.border_l(px(2.0)).border_color(moon.accent_agent)
                    })
                    .child(content),
            )
            .when_some(timer_progress, |this, progress| {
                let fill_color = if is_agent {
                    moon.accent_agent.opacity(0.6)
                } else {
                    moon.accent_human.opacity(0.5)
                };
                this.child(
                    div().w_full().h(px(2.0)).bg(colors.border_variant).child(
                        div()
                            .h_full()
                            .w(relative(progress.clamp(0.0, 1.0)))
                            .bg(fill_color),
                    ),
                )
            })
            .into_any_element(),
        )
    }

    fn render_exiting_toast(
        &self,
        item: &ExitingToast,
        sample: ToastMotionSample,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let shadows = elevated_card_shadows(cx);

        v_flex()
            .id(("moon-toast-exiting", item.id.0))
            .w(TOAST_WIDTH)
            .min_h(TOAST_MIN_HEIGHT)
            .relative()
            .top(sample.translate_y)
            .opacity(sample.opacity)
            .rounded(TOAST_RADIUS)
            .bg(moon.surface_elevated)
            .border(moon_tokens.border_width)
            .border_color(colors.border)
            .when(!shadows.is_empty(), |this| this.shadow(shadows))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .when(item.is_agent, |this| {
                        this.border_l(px(2.0)).border_color(moon.accent_agent)
                    })
                    .px(px(14.0))
                    .py(px(12.0))
                    .gap(px(10.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                Label::new(item.title.clone())
                                    .size(LabelSize::Custom(rems_from_px(13.0_f32)))
                                    .weight(FontWeight::SEMIBOLD),
                            )
                            .when_some(item.body.clone(), |this, body| {
                                this.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(colors.text_muted)
                                        .line_clamp(2)
                                        .child(body),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_overflow_chip(&self, overflow: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let label = ui_text::text!("+{count} in Notification center", count = overflow);

        h_flex()
            .id("moon-toast-overflow-chip")
            .occlude()
            .self_end()
            .px(px(10.0))
            .py(px(5.0))
            .gap(px(6.0))
            .rounded_full()
            .bg(moon.surface_elevated)
            .border(moon_tokens.border_width)
            .border_color(colors.border)
            .cursor_pointer()
            .hover(|style| style.bg(colors.element_hover))
            .on_click(cx.listener(|_, _, window, cx| {
                window.dispatch_action(ToggleNotificationCenter.boxed_clone(), cx);
                cx.stop_propagation();
            }))
            .child(
                Icon::new(IconName::Bell)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}

impl Focusable for ToastStack {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ToastStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let hub_ref = self.hub.read(cx);
        let overflow = hub_ref.overflow_count();
        let visible_ids = hub_ref.visible_ids();

        let mut exiting_elements = Vec::new();
        for item in &self.exiting {
            let elapsed = now.saturating_duration_since(item.started_at);
            if let Some(sample) = sample_toast_exit(elapsed, reduce_motion) {
                window.request_animation_frame();
                exiting_elements.push(self.render_exiting_toast(item, sample, cx));
            }
        }

        if visible_ids.is_empty() && exiting_elements.is_empty() && overflow == 0 {
            return div().id("moon-toast-stack-empty").into_any_element();
        }

        let mut cards = Vec::with_capacity(visible_ids.len());
        for id in visible_ids {
            let timer_progress = self.hub.read(cx).timer_progress(id, now);
            let motion = self.entered_at.get(&id).and_then(|started_at| {
                sample_toast_enter(now.saturating_duration_since(*started_at), reduce_motion)
            });
            if let Some(card) = self.render_toast_card(id, timer_progress, motion, window, cx) {
                cards.push(card);
            }
        }

        v_flex()
            .id("moon-toast-stack")
            .w(TOAST_WIDTH)
            .gap(TOAST_STACK_GAP)
            .track_focus(&self.focus_handle)
            .on_hover(cx.listener(|this, hovered, _window, cx| {
                this.set_hovered(*hovered, cx);
            }))
            .when(overflow > 0, |this| {
                this.child(self.render_overflow_chip(overflow, cx))
            })
            .children(exiting_elements)
            .children(cards)
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// NotificationCenter (04 C.12.2, 03 §5.2, 07 §2)
// ---------------------------------------------------------------------------

pub struct NotificationCenter {
    hub: Entity<NotificationHub>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    filter: NoticeFilter,
    selected_index: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl NotificationCenter {
    pub fn new(hub: Entity<NotificationHub>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        hub.update(cx, |hub, cx| hub.mark_all_read(cx));
        let observe_sub = cx.observe(&hub, |this, hub, cx| {
            let count = this.filtered_ids(hub.read(cx)).len();
            if count == 0 {
                this.selected_index = None;
            } else if let Some(index) = this.selected_index
                && index >= count
            {
                this.selected_index = Some(count - 1);
            }
            cx.notify();
        });
        Self {
            hub,
            focus_handle,
            scroll_handle: ScrollHandle::new(),
            filter: NoticeFilter::All,
            selected_index: None,
            _subscriptions: vec![observe_sub],
        }
    }

    pub fn filter(&self) -> NoticeFilter {
        self.filter
    }

    pub fn set_filter(&mut self, filter: NoticeFilter, cx: &mut Context<Self>) {
        if self.filter != filter {
            self.filter = filter;
            self.selected_index = None;
            cx.notify();
        }
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected_index
    }

    /// Returns filtered notice IDs ordered newest-first for Notification center display.
    pub fn filtered_ids(&self, hub: &NotificationHub) -> Vec<NoticeId> {
        hub.history()
            .iter()
            .rev()
            .filter(|stored| self.filter.matches(&stored.notice))
            .map(|stored| stored.id)
            .collect()
    }

    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        let count = self.filtered_ids(self.hub.read(cx)).len();
        if count == 0 {
            self.selected_index = None;
            return;
        }
        self.selected_index = Some(match self.selected_index {
            Some(index) => (index + 1) % count,
            None => 0,
        });
        cx.notify();
    }

    pub fn select_previous(&mut self, cx: &mut Context<Self>) {
        let count = self.filtered_ids(self.hub.read(cx)).len();
        if count == 0 {
            self.selected_index = None;
            return;
        }
        self.selected_index = Some(match self.selected_index {
            Some(0) | None => count - 1,
            Some(index) => index - 1,
        });
        cx.notify();
    }

    pub fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.filtered_ids(self.hub.read(cx));
        let Some(index) = self.selected_index else {
            return;
        };
        let Some(&id) = ids.get(index) else {
            return;
        };
        let (action, target) = match self.hub.read(cx).notice(id) {
            Some(stored) => (
                stored
                    .notice
                    .actions
                    .first()
                    .map(|entry| entry.action.boxed_clone()),
                stored.notice.target.clone(),
            ),
            None => (None, None),
        };
        if let Some(action) = action {
            window.dispatch_action(action, cx);
            cx.emit(DismissEvent);
        } else if let Some(target) = target {
            dispatch_notice_target(&target, window, cx);
            cx.emit(DismissEvent);
        }
    }

    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.hub.update(cx, |hub, cx| hub.clear_history(cx));
        self.selected_index = None;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn render_filter_tab(
        &self,
        filter: NoticeFilter,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.filter == filter;
        let colors = cx.theme().colors().clone();
        let moon = cx.theme().moon().clone();
        h_flex()
            .id(("notification-filter", filter as usize))
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .when(active, |this| {
                this.bg(moon.accent_human.opacity(0.16))
                    .border_1()
                    .border_color(moon.accent_human.opacity(0.4))
            })
            .when(!active, |this| {
                this.hover(|style| style.bg(colors.element_hover))
            })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.set_filter(filter, cx);
                cx.stop_propagation();
            }))
            .child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .color(if active { Color::Default } else { Color::Muted }),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        row_index: usize,
        id: NoticeId,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = cx.theme().colors().clone();
        let moon = cx.theme().moon().clone();
        let (title, body, age, source_label, is_agent, target, icon_el, raw_actions) = {
            let hub = self.hub.read(cx);
            let stored = hub.notice(id)?;
            let notice = &stored.notice;
            let posted_at = hub.posted_at(id).unwrap_or(notice.created_at);
            let age = format_relative_age(now.saturating_duration_since(posted_at));
            let source_label = notice_source_label(&notice.source);
            let raw_actions: Vec<_> = notice
                .actions
                .iter()
                .take(2)
                .map(|entry| (entry.label.clone(), entry.action.boxed_clone(), entry.style))
                .collect();
            (
                notice.title.clone(),
                notice.body.clone(),
                age,
                source_label,
                notice.is_agent_notice(),
                notice.target.clone(),
                render_notice_icon(id, notice, cx),
                raw_actions,
            )
        };
        let selected = self.selected_index == Some(row_index);

        let actions: Vec<AnyElement> = raw_actions
            .into_iter()
            .enumerate()
            .map(|(action_ix, (label, action_box, style))| {
                let button_style = button_style_for_notice_action(style);
                Button::new(("center-action", id.0 * 10 + action_ix as u64), label)
                    .style(button_style)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.dispatch_action(action_box.boxed_clone(), cx);
                        this.dismiss(cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element()
            })
            .collect();

        Some(
            h_flex()
                .id(("notification-row", id.0))
                .w_full()
                .min_h(NOTIFICATION_ROW_MIN_HEIGHT)
                .items_start()
                .gap(px(10.0))
                .px(px(14.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(colors.border_variant)
                .when(is_agent, |this| {
                    this.border_l(px(2.0)).border_color(moon.accent_agent)
                })
                .when(selected, |this| this.bg(colors.element_selected))
                .when(!selected, |this| {
                    this.hover(|style| style.bg(colors.element_hover))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.selected_index = Some(row_index);
                    if let Some(target) = &target {
                        dispatch_notice_target(target, window, cx);
                        this.dismiss(cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(div().pt(px(2.0)).child(icon_el))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.0))
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    Label::new(title)
                                        .size(LabelSize::Custom(rems_from_px(13.0_f32)))
                                        .weight(FontWeight::SEMIBOLD),
                                )
                                .child(Label::new(age).size(LabelSize::XSmall).color(Color::Muted)),
                        )
                        .when_some(body, |this, body| {
                            this.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(colors.text_muted)
                                    .line_clamp(2)
                                    .child(body),
                            )
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    Label::new(source_label)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .when(!actions.is_empty(), |this| {
                                    this.child(h_flex().gap(px(6.0)).children(actions))
                                }),
                        ),
                )
                .child(
                    IconButton::new(("notification-remove", id.0), IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.hub.update(cx, |hub, cx| hub.retract(id, cx));
                            cx.stop_propagation();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_section_header(label: SharedString, cx: &App) -> AnyElement {
        div()
            .w_full()
            .px(px(14.0))
            .py(px(6.0))
            .bg(cx.theme().moon().surface_sunken)
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .weight(FontWeight::SEMIBOLD)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}

impl EventEmitter<DismissEvent> for NotificationCenter {}

impl Focusable for NotificationCenter {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NotificationCenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let theme = cx.theme().clone();
        let moon = theme.moon().clone();
        let moon_tokens = theme.moon_tokens().clone();
        let colors = theme.colors().clone();
        let border_color = if moon_tokens.high_contrast {
            moon.border_control
        } else {
            colors.border
        };
        let shadows = elevated_card_shadows(cx);

        let filtered_ids = self.filtered_ids(self.hub.read(cx));
        let total_history = self.hub.read(cx).history().len();
        let mut now_rows = Vec::new();
        let mut earlier_rows = Vec::new();
        for (row_index, id) in filtered_ids.iter().copied().enumerate() {
            let group = self.hub.read(cx).group_for(id, now);
            if let Some(row) = self.render_row(row_index, id, now, cx) {
                match group {
                    NoticeGroup::Now => now_rows.push(row),
                    NoticeGroup::Earlier => earlier_rows.push(row),
                }
            }
        }
        let is_empty = now_rows.is_empty() && earlier_rows.is_empty();

        v_flex()
            .id("moon-notification-center")
            .occlude()
            .w(NOTIFICATION_CENTER_WIDTH)
            .max_h(NOTIFICATION_CENTER_MAX_HEIGHT)
            .rounded(TOAST_RADIUS)
            .bg(moon.surface_elevated)
            .border(moon_tokens.border_width)
            .border_color(border_color)
            .when(!shadows.is_empty(), |this| this.shadow(shadows))
            .overflow_hidden()
            .role(Role::Dialog)
            .aria_label(ui_text::text!("Notifications"))
            .key_context("NotificationCenter")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| {
                this.dismiss(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _window, cx| {
                this.select_next(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _window, cx| {
                this.select_previous(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.activate_selected(window, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            // Header
            .child(
                h_flex()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .items_center()
                            .child(
                                Icon::new(IconName::Bell)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(ui_text::text!("Notifications"))
                                    .size(LabelSize::Custom(rems_from_px(14.0_f32)))
                                    .weight(FontWeight::SEMIBOLD),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(4.0))
                            .items_center()
                            .child(
                                Button::new("notification-clear-all", ui_text::text!("Clear all"))
                                    .style(ButtonStyle::Subtle)
                                    .size(ButtonSize::Compact)
                                    .disabled(total_history == 0)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.clear_all(cx);
                                        cx.stop_propagation();
                                    })),
                            )
                            .child(
                                IconButton::new("notification-center-close", IconName::Close)
                                    .icon_size(IconSize::Small)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.dismiss(cx);
                                        cx.stop_propagation();
                                    })),
                            ),
                    ),
            )
            // Filter tabs (All · Agents · System)
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .gap(px(4.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(self.render_filter_tab(NoticeFilter::All, ui_text::text!("All"), cx))
                    .child(self.render_filter_tab(
                        NoticeFilter::Agents,
                        ui_text::text!("Agents"),
                        cx,
                    ))
                    .child(self.render_filter_tab(
                        NoticeFilter::System,
                        ui_text::text!("System"),
                        cx,
                    )),
            )
            // Body
            .child(if is_empty {
                v_flex()
                    .id("notification-center-empty")
                    .w_full()
                    .px(px(24.0))
                    .py(px(40.0))
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        Icon::new(IconName::Bell)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(ui_text::text!("All quiet"))
                            .size(LabelSize::Custom(rems_from_px(14.0_f32)))
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(colors.text_muted)
                            .text_center()
                            .child(ui_text::text!(
                                "Notifications from Moon and your agents will appear here."
                            )),
                    )
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx)
                    .child(
                        v_flex()
                            .id("notification-center-list")
                            .w_full()
                            .max_h(px(440.0))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .when(!now_rows.is_empty(), |this| {
                                this.child(Self::render_section_header(ui_text::text!("Now"), cx))
                                    .children(now_rows)
                            })
                            .when(!earlier_rows.is_empty(), |this| {
                                this.child(Self::render_section_header(
                                    ui_text::text!("Earlier"),
                                    cx,
                                ))
                                .children(earlier_rows)
                            }),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }
}

/// Renders the anchored Notification center overlay in the bottom-right workspace corner.
pub(crate) fn render_notification_center_overlay(
    center: &Entity<NotificationCenter>,
    right_rail_width: Pixels,
) -> AnyElement {
    div()
        .id("moon-notification-center-overlay")
        .absolute()
        .right(right_rail_width.max(Pixels::ZERO) + TOAST_MARGIN)
        .bottom(TOAST_MARGIN)
        .child(center.clone())
        .into_any_element()
}

// ---------------------------------------------------------------------------
// NotificationBell status bar item (04 C.12.2, 07 §6)
// ---------------------------------------------------------------------------

pub struct NotificationBell {
    hub: Entity<NotificationHub>,
    _subscription: Subscription,
}

impl NotificationBell {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let hub = moon_notify::ensure_global_hub(cx);
        let subscription = cx.observe(&hub, |_, _, cx| cx.notify());
        Self {
            hub,
            _subscription: subscription,
        }
    }

    pub fn new_with_hub(hub: Entity<NotificationHub>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&hub, |_, _, cx| cx.notify());
        Self {
            hub,
            _subscription: subscription,
        }
    }

    pub fn unread_count(&self, cx: &App) -> usize {
        self.hub.read(cx).unread_count()
    }

    pub fn has_attention(&self, cx: &App) -> bool {
        self.hub.read(cx).has_unread_attention()
    }
}

impl StatusItemView for NotificationBell {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _cx: &App) -> Option<HideStatusItem> {
        None
    }
}

impl Render for NotificationBell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hub = self.hub.read(cx);
        let unread = hub.unread_count();
        let has_attention = hub.has_unread_attention();
        let moon = cx.theme().moon();

        h_flex()
            .id("notification-bell")
            .h(px(20.0))
            .px(px(4.0))
            .gap(px(4.0))
            .items_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .tooltip(Tooltip::for_action_title(
                ui_text::text!("Notifications"),
                &ToggleNotificationCenter,
            ))
            .on_click(|_, window, cx| {
                window.dispatch_action(ToggleNotificationCenter.boxed_clone(), cx);
            })
            .child(Icon::new(IconName::Bell).size(IconSize::XSmall).color(
                if has_attention || unread > 0 {
                    Color::Default
                } else {
                    Color::Muted
                },
            ))
            .when(has_attention, |this| {
                this.child(StatusGlyph::new(StatusGlyphKind::AgentNeedsYou))
            })
            .when(!has_attention && unread > 0, |this| {
                this.child(div().size(px(6.0)).rounded_full().bg(moon.accent_human))
            })
            .when(unread > 0, |this| {
                this.child(
                    Label::new(unread.to_string())
                        .size(LabelSize::Custom(rems_from_px(11.0_f32)))
                        .color(Color::Muted),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{Bounds, Role, TestAppContext, px, size};
    use moon_notify::{
        DefaultChannelRouter, Notice, NoticeAction, NoticeActionStyle, NoticeFilter, NoticeKind,
        NoticeSource, NotificationHub, RouteContext,
    };
    use smallvec::smallvec;

    use super::*;
    use crate::{
        Workspace,
        moon_frame::{compute_toast_placement, register_toast_anchor, resolve_toast_anchor},
        tests::init_test,
    };
    use fs::FakeFs;
    use project::Project;
    use serde_json::json;
    use util::path;

    gpui::actions!(toast_stack_test, [CustomToastAction]);

    fn make_notice(kind: NoticeKind, title: &'static str) -> Notice {
        Notice {
            source: NoticeSource::Moon,
            kind,
            title: title.into(),
            body: None,
            actions: smallvec![],
            dedupe_key: None,
            target: None,
            created_at: Instant::now(),
        }
    }

    #[test]
    fn tide_motion_enter_exit_and_reduce_motion_match_07() {
        let enter_start = sample_toast_enter(Duration::ZERO, false).expect("enter start");
        assert_eq!(enter_start.translate_y, px(12.0));
        assert!(enter_start.opacity <= 0.01);

        let enter_mid = sample_toast_enter(Duration::from_millis(120), false).expect("enter mid");
        assert!(enter_mid.translate_y < px(12.0) && enter_mid.translate_y > px(0.0));
        assert!(enter_mid.opacity > 0.0 && enter_mid.opacity < 1.0);
        assert!(sample_toast_enter(Duration::from_millis(240), false).is_none());

        let exit_mid = sample_toast_exit(Duration::from_millis(80), false).expect("exit mid");
        assert!(exit_mid.translate_y > px(0.0) && exit_mid.translate_y < px(8.0));
        assert!(exit_mid.opacity > 0.0 && exit_mid.opacity < 1.0);
        assert!(sample_toast_exit(Duration::from_millis(160), false).is_none());

        // Reduce Motion: opacity-only 120ms crossfade, zero translation.
        let reduced_enter =
            sample_toast_enter(Duration::from_millis(60), true).expect("reduced enter");
        assert_eq!(reduced_enter.translate_y, Pixels::ZERO);
        assert!((reduced_enter.opacity - 0.5).abs() < 0.01);
        assert!(sample_toast_enter(Duration::from_millis(120), true).is_none());

        let reduced_exit =
            sample_toast_exit(Duration::from_millis(60), true).expect("reduced exit");
        assert_eq!(reduced_exit.translate_y, Pixels::ZERO);
        assert!((reduced_exit.opacity - 0.5).abs() < 0.01);
        assert!(sample_toast_exit(Duration::from_millis(120), true).is_none());
    }

    #[test]
    fn key_contexts_roles_and_action_styles_match_canonical_spec() {
        assert_eq!(toast_key_context(NoticeKind::Info), "Toast");
        assert_eq!(toast_key_context(NoticeKind::AgentDone), "Toast");
        assert_eq!(
            toast_key_context(NoticeKind::AgentNeedsYou),
            "Toast approval"
        );

        assert_eq!(toast_aria_role(NoticeKind::Info), Role::Status);
        assert_eq!(toast_aria_role(NoticeKind::Warning), Role::Status);
        assert_eq!(toast_aria_role(NoticeKind::Error), Role::Alert);
        assert_eq!(toast_aria_role(NoticeKind::AgentError), Role::Alert);
        assert_eq!(toast_aria_role(NoticeKind::AgentNeedsYou), Role::Alert);

        assert_eq!(
            button_style_for_notice_action(NoticeActionStyle::PrimaryHuman),
            ButtonStyle::PrimaryHuman
        );
        assert_eq!(
            button_style_for_notice_action(NoticeActionStyle::Secondary),
            ButtonStyle::Secondary
        );
        assert_eq!(
            button_style_for_notice_action(NoticeActionStyle::DangerGhost),
            ButtonStyle::Danger
        );
    }

    #[gpui::test]
    async fn toast_accessibility_tree_exposes_status_and_alert(cx: &mut TestAppContext) {
        init_test(cx);
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));
        let (_stack, window_cx) =
            cx.add_window_view(|window, cx| ToastStack::new(hub.clone(), window, cx));
        window_cx.activate_accessibility();
        window_cx.update(|_, cx| {
            hub.update(cx, |hub, cx| {
                hub.post(
                    make_notice(NoticeKind::Info, "Ready"),
                    RouteContext::default(),
                    cx,
                );
                hub.post(
                    make_notice(NoticeKind::Error, "Failed"),
                    RouteContext::default(),
                    cx,
                );
            });
        });
        window_cx.run_until_parked();
        let tree = window_cx.update(|window, cx| {
            let _ = window.draw(cx);
            window.debug_a11y_tree_json().expect("accessibility tree")
        });
        let tree: serde_json::Value = serde_json::from_str(&tree).expect("valid tree JSON");
        let nodes = tree["nodes"].as_object().expect("tree nodes");
        let mut notices: Vec<_> = nodes
            .values()
            .filter_map(|node| {
                let aria = &node["aria"];
                let role = aria["role"].as_str()?;
                matches!(role, "Status" | "Alert").then(|| {
                    (
                        role.to_owned(),
                        aria["label"].as_str().unwrap_or_default().to_owned(),
                    )
                })
            })
            .collect();
        notices.sort();
        assert_eq!(
            notices,
            [
                ("Alert".into(), "Failed".into()),
                ("Status".into(), "Ready".into())
            ]
        );
    }

    #[gpui::test]
    async fn toast_stack_anchors_above_composer_and_pauses_timers_on_hover_or_focus(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));
        let (stack, window_cx) =
            cx.add_window_view(|window, cx| ToastStack::new(hub.clone(), window, cx));

        // Composer anchor registered -> placement sits 12px above composer top.
        let composer_bounds = Bounds {
            origin: gpui::point(px(996.0), px(720.0)),
            size: size(px(400.0), px(154.0)),
        };
        let _anchor_sub =
            window_cx.update(|_, cx| register_toast_anchor(cx, move |_, _| Some(composer_bounds)));
        window_cx.update(|window, cx| {
            let workspace_bounds = Bounds {
                origin: gpui::point(px(0.0), px(40.0)),
                size: size(px(1440.0), px(834.0)),
            };
            let anchor = resolve_toast_anchor(window, cx);
            assert_eq!(anchor, Some(composer_bounds));
            let placement = compute_toast_placement(workspace_bounds, px(44.0), anchor);
            assert_eq!(placement.width, px(360.0));
            assert_eq!(placement.right_inset, px(56.0));
            assert_eq!(placement.bottom_inset, px(166.0));
        });

        // BR-26: hover pauses auto-dismiss timers; unhover resumes.
        let id = window_cx.update(|_, cx| {
            stack.update(cx, |stack, cx| stack.set_window_active(true, cx));
            hub.update(cx, |hub, cx| {
                hub.post(
                    make_notice(NoticeKind::Info, "Ready"),
                    RouteContext::default(),
                    cx,
                )
            })
        });

        stack.update(window_cx, |stack, cx| stack.set_hovered(true, cx));
        assert!(hub.read_with(window_cx, |hub, _| hub.timers_paused()));

        window_cx.executor().advance_clock(Duration::from_secs(15));
        window_cx.executor().run_until_parked();
        assert!(hub.read_with(window_cx, |hub, _| hub.is_visible(id)));

        stack.update(window_cx, |stack, cx| stack.set_hovered(false, cx));
        assert!(!hub.read_with(window_cx, |hub, _| hub.timers_paused()));

        window_cx.executor().advance_clock(Duration::from_secs(5));
        window_cx.executor().run_until_parked();
        assert!(!hub.read_with(window_cx, |hub, _| hub.is_visible(id)));
    }

    #[gpui::test]
    async fn notification_center_filters_clears_and_toggles_in_workspace(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "main.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (workspace, window_cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let hub = window_cx.update(|_, cx| notification_hub(cx));
        hub.update(window_cx, |hub, cx| {
            let ctx = RouteContext::default();
            hub.post(
                Notice {
                    source: NoticeSource::Provider {
                        id: "codex".into(),
                        display: "Codex".into(),
                        icon: IconName::Sparkle,
                    },
                    kind: NoticeKind::AgentNeedsYou,
                    title: "Codex needs your call".into(),
                    body: Some("Run cargo test?".into()),
                    actions: smallvec![NoticeAction {
                        label: "Allow once".into(),
                        action: Box::new(CustomToastAction),
                        style: NoticeActionStyle::PrimaryHuman,
                        keybinding_context: Some("Toast && approval"),
                    }],
                    dedupe_key: None,
                    target: None,
                    created_at: Instant::now(),
                },
                ctx,
                cx,
            );
            hub.post(make_notice(NoticeKind::Info, "Rust is ready"), ctx, cx);
        });

        let bell =
            window_cx.update(|_, cx| cx.new(|cx| NotificationBell::new_with_hub(hub.clone(), cx)));
        bell.read_with(window_cx, |bell, cx| {
            assert_eq!(bell.unread_count(cx), 2);
            assert!(bell.has_attention(cx));
        });

        // Toggle Notification center open via canonical workspace action.
        workspace.update_in(window_cx, |workspace, window, cx| {
            workspace.toggle_notification_center(window, cx);
            assert!(workspace.is_notification_center_open());
        });

        // Opening Notification center marks items read and clears overflow count.
        assert_eq!(hub.read_with(window_cx, |hub, _| hub.unread_count()), 0);

        let center = workspace.read_with(window_cx, |workspace, _| {
            workspace
                .notification_center()
                .expect("notification center open")
        });
        center.update(window_cx, |center, cx| {
            assert_eq!(center.filtered_ids(hub.read(cx)).len(), 2);
            center.set_filter(NoticeFilter::Agents, cx);
            assert_eq!(center.filtered_ids(hub.read(cx)).len(), 1);
            center.set_filter(NoticeFilter::System, cx);
            assert_eq!(center.filtered_ids(hub.read(cx)).len(), 1);
            center.set_filter(NoticeFilter::All, cx);
            center.select_next(cx);
            assert_eq!(center.selected_index(), Some(0));
            center.clear_all(cx);
            assert!(center.filtered_ids(hub.read(cx)).is_empty());
        });

        workspace.update_in(window_cx, |workspace, window, cx| {
            workspace.toggle_notification_center(window, cx);
            assert!(!workspace.is_notification_center_open());
        });
    }

    #[gpui::test]
    async fn toast_stack_supports_approval_actions_and_esc_dismiss(cx: &mut TestAppContext) {
        init_test(cx);
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));
        let (stack, window_cx) =
            cx.add_window_view(|window, cx| ToastStack::new(hub.clone(), window, cx));

        let (approval_id, info_id) = hub.update(window_cx, |hub, cx| {
            let ctx = RouteContext::default();
            let approval_id = hub.post(
                Notice {
                    source: NoticeSource::Provider {
                        id: "codex".into(),
                        display: "Codex".into(),
                        icon: IconName::Sparkle,
                    },
                    kind: NoticeKind::AgentNeedsYou,
                    title: "Codex needs your call".into(),
                    body: Some("Run cargo test?".into()),
                    actions: smallvec![NoticeAction {
                        label: "Allow once".into(),
                        action: Box::new(CustomToastAction),
                        style: NoticeActionStyle::PrimaryHuman,
                        keybinding_context: Some("Toast && approval"),
                    }],
                    dedupe_key: None,
                    target: None,
                    created_at: Instant::now(),
                },
                ctx,
                cx,
            );
            let info_id = hub.post(make_notice(NoticeKind::Info, "Saved"), ctx, cx);
            (approval_id, info_id)
        });

        // Focusable toast handle points to the newest visible toast (for F6 navigation).
        stack.read_with(window_cx, |stack, cx| {
            assert!(stack.focusable_handle(cx).is_some());
            assert!(stack.focus_handle_for(approval_id).is_some());
            assert!(stack.focus_handle_for(info_id).is_some());
        });

        // Triggering approval action dismisses the approval toast; Esc dismisses info toast.
        stack.update_in(window_cx, |stack, window, cx| {
            stack.trigger_approval_action(approval_id, true, window, cx);
            stack.dismiss_notice(info_id, cx);
        });
        hub.read_with(window_cx, |hub, _| {
            assert!(!hub.is_visible(approval_id));
            assert!(!hub.is_visible(info_id));
            // Both remain accessible in Notification center history.
            assert_eq!(hub.history().len(), 2);
        });
    }
}
