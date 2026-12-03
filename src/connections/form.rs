//! The form for the selected connection, and the feedback shown under it.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea};
use gpui_kit::component::select::Select;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::store::{Safety, Tag};
use super::{ConnectionsView, TestState, assets};
use crate::db::{Accent, DriverKind, SslMode};
use crate::settings::ui_px;

/// The colour labels. These are fixed so a tag reads the same in every theme.
pub fn tag_color(tag: Tag) -> Option<Hsla> {
    match tag {
        Tag::None => None,
        Tag::Local => Some(rgb(0x22c55e).into()),
        Tag::Development => Some(rgb(0x3b82f6).into()),
        Tag::Staging => Some(rgb(0xf59e0b).into()),
        Tag::Production => Some(rgb(0xef4444).into()),
    }
}

pub(super) fn driver_short(kind: DriverKind) -> &'static str {
    kind.info().short
}

pub fn driver_color(kind: DriverKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind.info().accent {
        Accent::Blue => theme.blue,
        Accent::Yellow => theme.yellow,
        Accent::Cyan => theme.cyan,
        Accent::Red => theme.red,
        Accent::Green => theme.green,
        Accent::Magenta => theme.magenta,
        Accent::Orange => rgb(0xf97316).into(),
        Accent::Purple => rgb(0xa855f7).into(),
    }
}

/// What a mode does, spelled out under the control: two of the five accept
/// any certificate, and the default is one of them.
fn ssl_description(driver: DriverKind, mode: SslMode) -> &'static str {
    match mode {
        SslMode::Disable => "No encryption.",
        SslMode::Prefer if !driver.info().supports.tls_negotiation => {
            "No encryption: this server can't offer TLS on a plain port. Use Require or Verify for a TLS port."
        }
        SslMode::Prefer => {
            "Encrypted when the server supports it. The certificate is not verified."
        }
        SslMode::Require => "Always encrypted. The certificate is not verified.",
        SslMode::VerifyCa => {
            "Always encrypted, and the certificate is checked against the CA (under Advanced) or public roots, but not the host name."
        }
        SslMode::VerifyFull => {
            "Always encrypted, and the certificate and host name are checked against the CA (under Advanced) or public roots."
        }
    }
}

fn ssl_label(mode: SslMode) -> &'static str {
    match mode {
        SslMode::Disable => "Off",
        SslMode::Prefer => "Prefer",
        SslMode::Require => "Require",
        SslMode::VerifyCa => "Verify CA",
        SslMode::VerifyFull => "Verify",
    }
}

fn safety_description(safety: Safety, tag: Tag) -> String {
    match safety {
        Safety::ByTag => format!(
            "Production connections ask before writing; others don't. This one: {}.",
            safety.resolve(tag).label().to_lowercase()
        ),
        Safety::Off => "Statements and edits run without asking.".into(),
        Safety::Confirm => {
            "Asks before running statements that write, and before committing edits.".into()
        }
        Safety::ReadOnly => {
            "Refuses writes, and asks the server to refuse them too where it can.".into()
        }
    }
}

fn field(label: &'static str, input: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_1p5()
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(input)
}

impl ConnectionsView {
    pub(super) fn render_form(&self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let saved = self.saved();
        let title: SharedString = saved
            .map(|s| s.name.clone().into())
            .unwrap_or_else(|| "New connection".into());

        let segmented = |id: &'static str| {
            h_flex()
                .id(id)
                .gap_1()
                .p_1()
                .rounded(theme.radius)
                .bg(theme.muted)
        };

        let drivers = Select::new(&self.driver_select)
            .small()
            .placeholder("Database")
            .menu_width(px(240.));

        let info = self.driver.info();
        let ssl = segmented("ssl").children(SslMode::ALL.into_iter().map(|mode| {
            Button::new(SharedString::from(format!("ssl-{}", ssl_label(mode))))
                .label(ssl_label(mode))
                .xsmall()
                .ghost()
                .flex_1()
                .selected(self.ssl == mode)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ssl = mode;
                    cx.notify();
                }))
        }));

        let tags = h_flex().gap_1p5().children(Tag::ALL.into_iter().map(|tag| {
            let selected = self.tag == tag;
            let color = tag_color(tag);
            h_flex()
                .id(SharedString::from(format!("tag-{}", tag.label())))
                .gap_1p5()
                .px_2()
                .h(ui_px(24.))
                .rounded_full()
                .border_1()
                .text_xs()
                .cursor_pointer()
                .border_color(if selected {
                    color.unwrap_or(theme.ring)
                } else {
                    theme.border
                })
                .when(selected, |this| {
                    this.bg(color.unwrap_or(theme.muted).opacity(0.15))
                })
                .when(!selected, |this| {
                    this.text_color(theme.muted_foreground)
                        .hover(|this| this.bg(theme.muted))
                })
                .when_some(color, |this, color| {
                    this.child(div().size_2().rounded_full().bg(color))
                })
                .child(tag.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tag = tag;
                    cx.notify();
                }))
        }));

        let browse = |id: &'static str, target: &Entity<InputState>| {
            let target = target.clone();
            Button::new(id)
                .icon(IconName::FolderOpen)
                .small()
                .tooltip("Choose a file")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.browse_into(target.clone(), window, cx)
                }))
        };
        let with_browse = |id: &'static str, target: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .child(div().flex_1().child(Input::new(target).small()))
                .child(browse(id, target))
        };
        let note = |text: String| {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
        };

        let location = if info.file {
            v_flex().gap_3().child(field(
                "Database file",
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.path)))
                    .child(
                        Button::new("browse")
                            .icon(IconName::FolderOpen)
                            .label("Browse…")
                            .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                    ),
                cx,
            ))
        } else {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .child(field("Host", Input::new(&self.host), cx).flex_1())
                        .child(field("Port", Input::new(&self.port), cx).w(px(110.))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(field("User", Input::new(&self.user), cx).flex_1())
                        .child(
                            field("Password", Input::new(&self.password).mask_toggle(), cx)
                                .flex_1(),
                        ),
                )
                .child(field("Database", Input::new(&self.database), cx))
                .when(info.supports.tls, |this| {
                    this.child(
                        field("SSL", ssl, cx).child(note(
                            ssl_description(self.driver, self.ssl).to_string(),
                        )),
                    )
                })
                .when(info.supports.ssh, |this| {
                    this.child(
                        v_flex()
                            .gap_3()
                            .child(
                                Checkbox::new("ssh-enabled")
                                    .label("Connect through an SSH tunnel")
                                    .checked(self.ssh_enabled)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.ssh_enabled = *checked;
                                        this.reset_feedback();
                                        cx.notify();
                                    })),
                            )
                            .when(self.ssh_enabled, |this| {
                                this.child(
                                    v_flex()
                                        .gap_3()
                                        .pl_6()
                                        .child(
                                            h_flex()
                                                .gap_3()
                                                .child(
                                                    field("SSH host", Input::new(&self.ssh_host), cx)
                                                        .flex_1(),
                                                )
                                                .child(
                                                    field("Port", Input::new(&self.ssh_port), cx)
                                                        .w(px(110.)),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_3()
                                                .child(
                                                    field("SSH user", Input::new(&self.ssh_user), cx)
                                                        .flex_1(),
                                                )
                                                .child(
                                                    field(
                                                        "Password or passphrase",
                                                        Input::new(&self.ssh_secret).mask_toggle(),
                                                        cx,
                                                    )
                                                    .flex_1(),
                                                ),
                                        )
                                        .child(field(
                                            "Private key",
                                            with_browse("browse-ssh-key", &self.ssh_key),
                                            cx,
                                        ))
                                        .child(note(
                                            "Runs your system's ssh, so ~/.ssh/config, the agent, known hosts and jump hosts apply. The host and port above are as the SSH server sees them."
                                                .into(),
                                        )),
                                )
                            }),
                    )
                })
                .child(
                    Checkbox::new("save-password")
                        .label("Save passwords in the system keychain")
                        .checked(self.save_password)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.save_password = *checked;
                            cx.notify();
                        })),
                )
        };

        let safety = segmented("safety").children(Safety::ALL.into_iter().map(|safety| {
            Button::new(SharedString::from(format!("safety-{}", safety.label())))
                .label(safety.label())
                .xsmall()
                .ghost()
                .flex_1()
                .selected(self.safety == safety)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.safety = safety;
                    cx.notify();
                }))
        }));
        let safety =
            field("Safety", safety, cx).child(note(safety_description(self.safety, self.tag)));

        let advanced = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .id("advanced")
                    .gap_1()
                    .cursor_pointer()
                    .text_sm()
                    .font_medium()
                    .text_color(theme.muted_foreground)
                    .child(
                        Icon::new(if self.show_advanced {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .small(),
                    )
                    .child("Advanced")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_advanced = !this.show_advanced;
                        cx.notify();
                    })),
            )
            .when(self.show_advanced, |this| {
                this.child(
                    v_flex()
                        .gap_3()
                        .pl_6()
                        .when(info.supports.socket, |this| {
                            this.child(
                                field("Socket", with_browse("browse-socket", &self.socket), cx)
                                    .child(note(
                                        "A Unix socket to connect through instead of host and port."
                                            .into(),
                                    )),
                            )
                        })
                        .when(info.supports.tls, |this| {
                            this.child(field(
                                "CA certificate",
                                with_browse("browse-ca", &self.tls_ca),
                                cx,
                            ))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(
                                        field(
                                            "Client certificate",
                                            with_browse("browse-cert", &self.tls_cert),
                                            cx,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field(
                                            "Client key",
                                            with_browse("browse-key", &self.tls_key),
                                            cx,
                                        )
                                        .flex_1(),
                                    ),
                            )
                        })
                        .child(
                            field("Options", Textarea::new(&self.options).small(), cx).child(note(
                                "One key=value per line. connect_timeout (seconds) and init (statements run on connecting) work for every driver."
                                    .into(),
                            )),
                        ),
                )
            });

        let feedback = self.render_feedback(cx);

        let footer = h_flex()
            .gap_2()
            .when(saved.is_some(), |this| {
                this.child(
                    Button::new("delete")
                        .ghost()
                        .small()
                        .icon(assets::IconName::Trash)
                        .tooltip("Delete")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm_delete(window, cx)),
                        ),
                )
                .child(
                    Button::new("duplicate")
                        .ghost()
                        .small()
                        .icon(IconName::Copy)
                        .tooltip("Duplicate")
                        .on_click(cx.listener(|this, _, window, cx| this.duplicate(window, cx))),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("test")
                    .label("Test")
                    .loading(matches!(self.test, TestState::Running))
                    .on_click(cx.listener(|this, _, window, cx| this.test(window, cx))),
            )
            .child(Button::new("save").label("Save").on_click(cx.listener(
                |this, _, window, cx| {
                    this.save(window, cx);
                },
            )))
            .child(
                Button::new("connect")
                    .primary()
                    .label("Connect")
                    .loading(self.connecting)
                    .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
            );

        // The fields scroll; the feedback and the buttons stay put below them,
        // so Connect is always in reach.
        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .child(
                div()
                    .id("connection-form")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex().items_center().pt_6().pb_4().px_8().child(
                            v_flex()
                                .w_full()
                                .max_w(px(560.))
                                .gap_4()
                                .child(
                            h_flex()
                                .gap_3()
                                .child(div().text_xl().font_semibold().child(title))
                                .when_some(tag_color(self.tag), |this, color| {
                                    this.child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .text_xs()
                                            .font_medium()
                                            .bg(color.opacity(0.15))
                                            .text_color(color)
                                            .child(self.tag.label()),
                                    )
                                }),
                        )
                        .child(
                            field(
                                "Connection URL",
                                Input::new(&self.url).small().cleanable(true),
                                cx,
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "Paste or type one and the form fills itself. {} anywhere on this screen pastes too.",
                                        crate::workspace::shortcut("V")
                                    )),
                            ),
                        )
                        .child(field("Name", Input::new(&self.name), cx))
                        .child(field("Tag", tags, cx))
                        .child(field("Driver", drivers, cx))
                        .child(location)
                        .child(safety)
                        .child(advanced),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .items_center()
                    .px_8()
                    .py_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(560.))
                            .gap_3()
                            .children(feedback)
                            .child(footer),
                    ),
            )
    }

    /// Test results, errors and notices, most important first.
    fn render_feedback(&self, cx: &App) -> Vec<AnyElement> {
        let theme = cx.theme();
        let banner = |icon: IconName, color: Hsla, text: SharedString| {
            h_flex()
                .gap_2()
                .items_start()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(color.opacity(0.1))
                .border_1()
                .border_color(color.opacity(0.35))
                .text_sm()
                .text_color(color)
                .child(div().pt_0p5().child(Icon::new(icon).small()))
                .child(div().flex_1().min_w_0().child(text))
                .into_any_element()
        };
        let mut items = Vec::new();
        if let Some(error) = &self.error {
            items.push(banner(IconName::CircleAlert, theme.danger, error.clone()));
        }
        match &self.test {
            TestState::Idle | TestState::Running => {}
            TestState::Passed {
                description,
                elapsed,
            } => items.push(banner(
                IconName::CircleCheck,
                theme.success,
                format!("Connected to {description} in {} ms", elapsed.as_millis()).into(),
            )),
            TestState::Failed(error) => {
                items.push(banner(IconName::CircleX, theme.danger, error.clone()))
            }
        }
        if let Some(notice) = &self.notice {
            items.push(banner(
                IconName::TriangleAlert,
                theme.warning,
                notice.clone(),
            ));
        }
        items
    }
}
