use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui::{AnyElement, Hsla, PathBuilder, Pixels, Point, canvas, point};

use crate::{DisplaySize, DisplayText, LoopBudget, LoopKind, LoopLease, MoonEasing, prelude::*};

const EMPTY_STATE_BREATH_CYCLE: Duration = Duration::from_secs(4);

struct EmptyStateBreathState {
    started_at: Instant,
    lease: Option<LoopLease>,
}

/// Opacity for the empty-state illustration: 1 → 0.7 over 4s with tide easing.
pub fn empty_state_breath_opacity(elapsed: Duration) -> f32 {
    let cycle = EMPTY_STATE_BREATH_CYCLE.as_secs_f32().max(0.1);
    let t = (elapsed.as_secs_f32() / cycle) % 1.0;
    let phase = if t <= 0.5 { t * 2.0 } else { (1.0 - t) * 2.0 };
    let eased = (MoonEasing::Tide.curve())(phase);
    1.0 - 0.3 * eased
}

/// The 96×56 thin-line drawing above an empty-state title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmptyStateIllustration {
    /// A dashed new moon over a horizon arc, with three crater dots. Empty skies: search,
    /// recent projects, sessions.
    #[default]
    Horizon,
    /// A moon over two wave lines. Clean working trees.
    Waves,
}

/// Moon empty region: 96×56 illustration, italic display-md title, body ≤300px, at most one
/// action.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    subtitle: Option<AnyElement>,
    illustration: EmptyStateIllustration,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            illustration: EmptyStateIllustration::default(),
            action: None,
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(
            div()
                .text_center()
                .child(subtitle.into())
                .into_any_element(),
        );
        self
    }

    /// A subtitle with inline pieces such as a [`crate::Kbd`] or a mono branch name.
    pub fn subtitle_element(mut self, subtitle: impl IntoElement) -> Self {
        self.subtitle = Some(subtitle.into_any_element());
        self
    }

    pub fn illustration(mut self, illustration: EmptyStateIllustration) -> Self {
        self.illustration = illustration;
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Hsla) {
    let mut builder = PathBuilder::fill();
    let segments = 12;
    for step in 0..=segments {
        let angle = step as f32 / segments as f32 * TAU;
        let vertex = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn paint_circle_outline(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    dash: Option<&[Pixels]>,
    color: Hsla,
) {
    let mut builder = PathBuilder::stroke(px(1.));
    if let Some(dash) = dash {
        builder = builder.dash_array(dash);
    }
    let segments = 48;
    for step in 0..=segments {
        let angle = step as f32 / segments as f32 * TAU;
        let vertex = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Four wave crests of `q10 -6 20 0` (an SVG quadratic `t`-chain) from `x = 8` at height `y`.
fn paint_wave(window: &mut Window, origin: Point<Pixels>, y: f32, color: Hsla) {
    let mut builder = PathBuilder::stroke(px(1.));
    let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
    builder.move_to(at(8., y));
    for crest in 0..4 {
        let start = 8. + crest as f32 * 20.;
        let control_y = if crest % 2 == 0 { y - 6. } else { y + 6. };
        builder.curve_to(at(start + 20., y), at(start + 10., control_y));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn illustration(kind: EmptyStateIllustration, opacity: f32, cx: &App) -> impl IntoElement {
    let ink = cx.theme().colors().text_placeholder.opacity(opacity);
    let line = cx.theme().colors().border_selected.opacity(opacity);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
            match kind {
                EmptyStateIllustration::Horizon => {
                    let mut horizon = PathBuilder::stroke(px(1.));
                    horizon.move_to(at(4., 52.));
                    horizon.curve_to(at(92., 52.), at(48., 30.));
                    if let Ok(path) = horizon.build() {
                        window.paint_path(path, line);
                    }
                    paint_circle_outline(window, at(48., 26.), 14., Some(&[px(2.), px(3.)]), ink);
                    paint_dot(window, at(20., 10.), 1., ink);
                    paint_dot(window, at(78., 14.), 1.2, ink);
                    paint_dot(window, at(66., 4.), 0.8, ink);
                }
                EmptyStateIllustration::Waves => {
                    paint_wave(window, origin, 40., ink);
                    paint_wave(window, origin, 48., line);
                    paint_dot(window, at(48., 18.), 10., ink.opacity(0.5));
                }
            }
        },
    )
    .flex_none()
    .w(px(96.0))
    .h(px(56.0))
}

impl RenderOnce for EmptyState {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let breath_opacity = if cx.reduce_motion() {
            1.0
        } else {
            let state = window.use_keyed_state("empty_state_breath", cx, |window, cx| {
                EmptyStateBreathState {
                    started_at: Instant::now(),
                    lease: LoopBudget::acquire(window, cx, LoopKind::EmptyStateBreath),
                }
            });
            state.update(cx, |state, cx| {
                if state.lease.is_none() {
                    state.lease = LoopBudget::acquire(window, cx, LoopKind::EmptyStateBreath);
                }
                if let Some(lease) = &state.lease {
                    lease.request_frame_if_due(window);
                    empty_state_breath_opacity(state.started_at.elapsed())
                } else {
                    1.0
                }
            })
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(40.0))
            .gap(px(10.0))
            .text_center()
            .child(illustration(self.illustration, breath_opacity, cx))
            .child(
                div()
                    .mt(px(6.0))
                    .child(DisplayText::new(self.title).size(DisplaySize::Medium)),
            )
            .when_some(self.subtitle, |this, subtitle| {
                this.child(
                    h_flex()
                        .max_w(px(300.0))
                        .flex_wrap()
                        .justify_center()
                        .items_center()
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .text_color(cx.theme().colors().text_muted)
                        .child(subtitle),
                )
            })
            .children(self.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breath_opacity_starts_at_one_and_dips_mid_cycle() {
        assert!((empty_state_breath_opacity(Duration::ZERO) - 1.0).abs() < 0.01);
        let mid = empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE / 2);
        assert!(
            (mid - 0.7).abs() < 0.05,
            "mid-cycle opacity should be ~0.7, got {mid}"
        );
        assert!((empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE) - 1.0).abs() < 0.01);
    }
}
