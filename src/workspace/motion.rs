//! Motion the views share, kept short and eased so it helps the eye follow
//! a change rather than making anyone wait for it. GPUI holds every one of
//! these still when the system asks for reduced motion.

use std::time::Duration;

pub use gpui_kit::base::animation::ease_out_cubic;
use gpui_kit::base::motion::Transition;
use gpui_kit::*;

/// Something appearing in place: a banner, a bar, a view switched to.
pub const ENTER: Duration = Duration::from_millis(160);
/// A panel sliding in or out, or a chevron turning.
pub const SLIDE: Duration = Duration::from_millis(180);
/// A changed cell lighting up, then settling to how edited cells look.
pub const FLASH: Duration = Duration::from_millis(700);
/// How far something entering rises into place.
const RISE: f32 = 4.;

/// An eased transition of `duration`, for `Presence` and `transition`.
pub fn eased(duration: Duration) -> Transition {
    Transition::new(duration).ease(ease_out_cubic)
}

/// Fades an element in as it rises a few pixels into place, the first time
/// it is drawn under `id`. Only for elements in the flow: it positions the
/// element relative to where it would be.
pub fn enter<E: Styled + IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    element.with_animation(
        id,
        Animation::new(ENTER).with_easing(ease_out_cubic),
        |this, delta| this.opacity(delta).relative().top(px(RISE * (1. - delta))),
    )
}

/// Fades an element in without moving it, for whole views, where any
/// movement would shift too much at once.
pub fn fade_in<E: Styled + IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    element.with_animation(
        id,
        Animation::new(ENTER).with_easing(ease_out_cubic),
        |this, delta| this.opacity(delta),
    )
}

/// Breathes an element's opacity for as long as it is drawn: something at
/// work, like a tab whose query is running.
pub fn pulse<E: Styled + IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
) -> AnimationElement<E> {
    element.with_animation(
        id,
        Animation::new(Duration::from_millis(1200))
            .repeat()
            .with_easing(pulsating_between(0.35, 1.)),
        |this, delta| this.opacity(delta),
    )
}
