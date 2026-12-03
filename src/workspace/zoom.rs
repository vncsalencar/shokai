//! Cmd+scroll (or Ctrl+scroll) over a SQL editor or a results table makes
//! its font bigger or smaller, and the size is saved like the one chosen in
//! Preferences.

use std::cell::Cell;

use gpui_kit::*;

use crate::settings::Settings;

/// Which font a zoom layer changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    Editor,
    Table,
}

impl Zoom {
    /// The sizes Preferences allows.
    fn limits(self) -> (f32, f32) {
        match self {
            Zoom::Editor => (8., 32.),
            Zoom::Table => (8., 28.),
        }
    }
}

/// How far a trackpad scrolls for one point of font size.
const PIXELS_PER_STEP: f32 = 24.;

thread_local! {
    /// Trackpad scrolling left over from the last event, short of a step.
    static PENDING: Cell<f32> = const { Cell::new(0.) };
}

/// A layer over an element that turns Cmd+scroll on it into zoom. It takes
/// the scroll before the element under it can, and leaves clicks alone.
pub fn layer(zoom: Zoom) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                let held = event.modifiers.platform || event.modifiers.control;
                if phase != DispatchPhase::Capture || !held || !hitbox.is_hovered(window) {
                    return;
                }
                cx.stop_propagation();
                let steps = match event.delta {
                    ScrollDelta::Lines(delta) => delta.y.signum() * delta.y.abs().ceil(),
                    ScrollDelta::Pixels(delta) => PENDING.with(|pending| {
                        let total = pending.get() + f32::from(delta.y);
                        let steps = (total / PIXELS_PER_STEP).trunc();
                        pending.set(total - steps * PIXELS_PER_STEP);
                        steps
                    }),
                };
                if steps != 0. {
                    resize(zoom, steps, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

fn resize(zoom: Zoom, steps: f32, cx: &mut App) {
    let (min, max) = zoom.limits();
    let appearance = Settings::appearance(cx);
    let current = match zoom {
        Zoom::Editor => appearance.editor_font_size,
        Zoom::Table => appearance.table_font_size,
    };
    let size = (current.round() + steps).clamp(min, max);
    if size == current {
        return;
    }
    Settings::update(cx, |settings| match zoom {
        Zoom::Editor => settings.appearance.editor_font_size = size,
        Zoom::Table => settings.appearance.table_font_size = size,
    });
}
