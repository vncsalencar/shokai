//! What a connection's safety setting does before anything runs: statements
//! that write are confirmed, or refused on a read-only connection. The
//! connection decides what writes, since only it knows its language.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::*;

use super::Source;
use crate::connections::Safety;
use crate::session::SharedConnection;

/// Runs `then` once `text` may run on the connection: at once when the
/// connection doesn't guard writes or the text doesn't write, after a
/// confirmation when it confirms them, and never when it's read-only, where
/// `refuse` gets the reason instead.
pub fn guard(
    source: &Source,
    connection: &SharedConnection,
    text: String,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
    refuse: impl FnOnce(String, &mut Window, &mut App) + 'static,
) {
    if source.safety == Safety::Off {
        // Deferred, since the caller is in the middle of updating itself.
        window.defer(cx, then);
        return;
    }
    let safety = source.safety;
    let name = source.name.clone();
    let task = connection.run(move |connection| connection.writes(&text));
    window
        .spawn(cx, async move |cx| {
            // A failed check counts as a write, so nothing slips past.
            let writes = task.await.unwrap_or(true);
            cx.update(|window, cx| {
                if !writes {
                    then(window, cx);
                } else if safety == Safety::ReadOnly {
                    refuse(
                        format!("{name} is read-only, and this would change it."),
                        window,
                        cx,
                    );
                } else {
                    confirm(
                        format!("Run this on {name}?"),
                        "It changes data or schema. This connection asks before anything that writes."
                            .into(),
                        "Run",
                        window,
                        cx,
                        then,
                    );
                }
            })
            .ok();
        })
        .detach();
}

/// Asks before something that writes, with the action's name on the button.
pub fn confirm(
    title: String,
    description: String,
    ok: &'static str,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let then = std::rc::Rc::new(std::cell::RefCell::new(Some(then)));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let then = then.clone();
        dialog
            .title(title.clone())
            .description(description.clone())
            .ok_text(ok)
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                if let Some(then) = then.borrow_mut().take() {
                    then(window, cx);
                }
                true
            })
    });
}
