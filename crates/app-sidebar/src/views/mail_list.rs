//! Inbox list of the Mail tab (read and unread, newest first; unread rows marked with an accent
//! bar, a dot and bold text): native rows from Graph and a native preview of the clicked
//! message, no web view. "Open in Outlook" (preview or header) switches to full Outlook (on
//! Windows, in the app) or to the browser.

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::widgets::{icon, page_header};
use crate::app_state::AppState;
use crate::format;
use crate::i18n::tr;
use crate::mail_files::Part;
use crate::mail_preview::MailPreview;
use crate::mail_unread::mail_changed;
use crate::mail_unread::{MailFilter, OUTLOOK_MAIL_URL};
use crate::mail_workspace::{Action, Compose, Editor, FOLDERS};
use crate::theme;
use app_ui_kit::render::render_blocks;
use app_ui_kit::widgets::dot;

const HEADER_BUTTON_SIZE: f32 = 32.;

/// Embedded Outlook when the platform has it and the user wants it; the browser otherwise
/// (`mail_window`: a tab of the default browser, or a window of the browser picked for Mail).
pub fn opens_in_app(state: &AppState) -> bool {
    crate::mail_embed::available() && state.mail_open_in_app
}

pub fn open_link(state: &Entity<AppState>, link: String, cx: &mut App) {
    if opens_in_app(state.read(cx)) {
        state.update(cx, |state, cx| state.open_outlook(Some(link), cx));
    } else {
        let store = state.read(cx).store.clone();
        crate::mail_window::open(&store, &link, cx);
    }
}

pub fn header(state: &Entity<AppState>) -> Div {
    let refresh = state.clone();
    let inbox = state.clone();
    page_header(&tr("rail.mail"))
        .child(header_button(
            "mail-refresh",
            IconName::RefreshCw,
            tr("mail.refresh"),
            move |cx| {
                refresh.update(cx, |state, cx| {
                    state.refresh_mail_folders(cx);
                    state.refresh_mail_unread(cx);
                    state.refresh_mail_messages(cx);
                })
            },
        ))
        .child(header_button(
            "mail-open-outlook",
            IconName::ExternalLink,
            tr("mail.open_outlook"),
            move |cx| open_link(&inbox, OUTLOOK_MAIL_URL.to_owned(), cx),
        ))
}

fn header_button(
    id: &'static str,
    glyph: IconName,
    tooltip: String,
    on_click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(HEADER_BUTTON_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(icon(glyph, 16., theme::text_soft()))
        .on_click(move |_, _, cx| on_click(cx))
}

pub fn body(state: &Entity<AppState>, cx: &App) -> AnyElement {
    let app = state.read(cx);
    let mailbox = &app.mailbox;
    let tools = h_flex()
        .gap(px(6.))
        .flex_wrap()
        .child(action(
            state,
            "mail-search",
            tr("common.search"),
            false,
            |app, window, cx| app.mail_search_box(window, cx),
        ))
        .when(!app.mode.read_only && mailbox.composer.is_none(), |bar| {
            bar.child(action(
                state,
                "mail-new",
                tr("mail.new"),
                true,
                |app, window, cx| app.compose_mail(Compose::New, window, cx),
            ))
        });
    let collapsed = mailbox.folders_collapsed;
    let toggle = state.clone();
    let label = |index: usize| {
        let name = &mailbox.tree.nodes[index].name;
        if name.is_empty() {
            tr(&format!("mail.{}", FOLDERS[index]))
        } else {
            name.clone()
        }
    };
    let title = if !mailbox.query.is_empty() {
        tr("common.search")
    } else {
        label(mailbox.folder)
    };
    let folders =
        v_flex()
            .w_full()
            .flex_none()
            .child(
                h_flex()
                    .id("mail-folders")
                    .h(px(28.))
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(icon(
                        if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        14.,
                        theme::text_muted(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(if collapsed {
                                title
                            } else if !app.own_email.is_empty() {
                                app.own_email.clone()
                            } else {
                                tr("mail.folders")
                            }),
                    )
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, |app, cx| {
                            app.mailbox.folders_collapsed = !app.mailbox.folders_collapsed;
                            mail_changed(cx);
                        })
                    }),
            )
            .when(!collapsed, |group| {
                let rows = mailbox.tree.visible();
                let height = (rows.len().min(7) as f32) * 28.;
                group.child(
                    div()
                        .id("mail-folder-scroll")
                        .w_full()
                        .h(px(height))
                        .overflow_y_scrollbar()
                        .child(v_flex().w_full().children(rows.into_iter().map(
                            |(index, depth)| {
                                let selected = index == mailbox.folder && mailbox.query.is_empty();
                                let folder = &mailbox.tree.nodes[index];
                                let expanded = mailbox.tree.expanded.contains(&index);
                                let glyph = match FOLDERS.get(index).copied() {
                                    Some("inbox") => IconName::Inbox,
                                    Some("drafts") => IconName::FilePen,
                                    Some("sentitems") => IconName::Send,
                                    Some("deleteditems") => IconName::Trash,
                                    Some("junkemail") => IconName::MailWarning,
                                    Some("archive") => IconName::Archive,
                                    _ if expanded => IconName::FolderOpen,
                                    _ => IconName::Folder,
                                };
                                let unread = if index == 0 {
                                    app.mail_unread.unwrap_or(folder.unread)
                                } else {
                                    folder.unread
                                };
                                let toggle = state.clone();
                                let state = state.clone();
                                h_flex()
                                    .id(("mail-folder", index))
                                    .h(px(28.))
                                    .flex_none()
                                    .w_full()
                                    .items_center()
                                    .gap(px(8.))
                                    .pl(px(6. + depth.min(6) as f32 * 14.))
                                    .pr(px(10.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .when(selected, |row| row.bg(theme::text().opacity(0.12)))
                                    .when(!selected, |row| {
                                        row.hover(|row| row.bg(theme::popup_hover()))
                                    })
                                    .child(div().size(px(16.)).flex_none().when(
                                        folder.has_children,
                                        |slot| {
                                            slot.child(
                                                div()
                                                    .id(("mail-expand", index))
                                                    .size_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(icon(
                                                        if expanded {
                                                            IconName::ChevronDown
                                                        } else {
                                                            IconName::ChevronRight
                                                        },
                                                        14.,
                                                        theme::text_soft(),
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        toggle.update(cx, |app, cx| {
                                                            app.toggle_mail_children(index, cx)
                                                        })
                                                    }),
                                            )
                                        },
                                    ))
                                    .child(icon(glyph, 16., theme::text_soft()))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.))
                                            .text_color(theme::text())
                                            .when(selected, |text| {
                                                text.font_weight(FontWeight::SEMIBOLD)
                                            })
                                            .child(label(index)),
                                    )
                                    .when(unread > 0, |row| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .text_size(px(12.))
                                                .text_color(theme::accent_text())
                                                .child(unread.to_string()),
                                        )
                                    })
                                    .on_click(move |_, _, cx| {
                                        state.update(cx, |app, cx| {
                                            if app.mailbox.busy {
                                                return;
                                            }
                                            app.mailbox.search = None;
                                            app.select_mail_folder(index, String::new(), cx);
                                        })
                                    })
                            },
                        ))),
                )
            });
    v_flex()
        .flex_1()
        .min_h_0()
        .child(
            v_flex()
                .flex_none()
                .gap(px(6.))
                .px(px(12.))
                .child(tools)
                .when_some(mailbox.search.as_ref(), |bar, input| {
                    bar.child(
                        h_flex()
                            .gap(px(4.))
                            .child(div().flex_1().min_w_0().child(Input::new(input)))
                            .child(action(
                                state,
                                "mail-find",
                                tr("common.search"),
                                true,
                                |app, _, cx| {
                                    let term = app
                                        .mailbox
                                        .search
                                        .as_ref()
                                        .unwrap()
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_owned();
                                    app.select_mail_folder(app.mailbox.folder, term, cx);
                                },
                            )),
                    )
                })
                .child(folders),
        )
        .child(rows(state, cx))
        .when(mailbox.next.is_some() && !mailbox.loading, |list| {
            list.child(action(
                state,
                "mail-more",
                tr("mail.more"),
                false,
                |app, _, cx| app.load_mail_page(true, cx),
            ))
        })
        .into_any_element()
}

fn rows(state: &Entity<AppState>, cx: &App) -> AnyElement {
    let app = state.read(cx);
    if app.mail_messages.is_empty() {
        let text = if app.mail_messages_failed {
            tr("mail.list_failed")
        } else if app.mail_messages_loaded {
            tr("mail.no_mail")
        } else {
            tr("mail.loading")
        };
        return div()
            .px(px(16.))
            .py(px(12.))
            .text_size(px(13.))
            .text_color(theme::text_muted())
            .child(text)
            .into_any_element();
    }
    // Counts describe loaded messages, not the mailbox-wide badge on the rail.
    let filters = h_flex()
        .flex_wrap()
        .flex_none()
        .gap(px(6.))
        .items_center()
        .px(px(12.))
        .py(px(8.))
        .children(
            [
                ("mail-all", MailFilter::All, "state.activity.filter.all"),
                (
                    "mail-unread",
                    MailFilter::Unread,
                    "state.activity.filter.unread",
                ),
                ("mail-files", MailFilter::Files, "shared_tab.filter_files"),
            ]
            .into_iter()
            .map(|(id, filter, key)| {
                let count = app
                    .mail_messages
                    .iter()
                    .filter(|m| filter.matches(m))
                    .count();
                let state = state.clone();
                app_ui_kit::widgets::filter_pill(id, app.mail_filter == filter)
                    .child(format!("{} {count}", tr(key)))
                    .on_click(move |_, _, cx| {
                        state.update(cx, |app, cx| app.set_mail_filter(filter, cx))
                    })
            }),
        );
    let container =
        v_flex()
            .flex_1()
            .min_h_0()
            .child(filters)
            .when(app.mail_messages_failed, |list| {
                list.child(
                    div()
                        .px(px(16.))
                        .pb(px(8.))
                        .text_size(px(12.))
                        .text_color(theme::text_soft())
                        .child(tr("mail.list_failed")),
                )
            });
    if !app
        .mail_messages
        .iter()
        .any(|mail| app.mail_filter.matches(mail))
    {
        return container
            .child(
                div()
                    .px(px(16.))
                    .py(px(12.))
                    .text_size(px(13.))
                    .text_color(theme::text_muted())
                    .child(tr(match app.mail_filter {
                        MailFilter::Files => "composer.attach.no_results",
                        MailFilter::Unread => "state.activity.empty.unread",
                        MailFilter::All => "mail.no_mail",
                    })),
            )
            .into_any_element();
    }
    let today = Local::now().date_naive();
    let previewed = app
        .mail_preview
        .as_ref()
        .map(|preview| preview.id().to_owned());
    let rows = app
        .mail_messages
        .iter()
        .enumerate()
        .filter(|(_, mail)| app.mail_filter.matches(mail))
        .map(|(index, mail)| {
            let is_selected = previewed.as_deref() == Some(mail.id.as_str());
            let unread = !mail.is_read;
            let mail_for_click = mail.clone();
            let time = mail
                .received
                .map(|time| format::channel_time_label(time, today, app_base::format::Zone::Local))
                .unwrap_or_default();
            let subject = if mail.subject.is_empty() {
                tr("mail.no_subject")
            } else {
                mail.subject.clone()
            };
            let state = state.clone();
            v_flex()
                .id(("mail-row", index))
                .relative()
                .mx(px(8.))
                .px(px(10.))
                .py(px(8.))
                .when(is_selected, |row| row.bg(theme::surface_raised()))
                .gap(px(2.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::popup_hover()))
                // Unread: accent bar on the left edge, dot, bold sender and subject, accent time.
                .when(unread, |row| {
                    row.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(10.))
                            .bottom(px(10.))
                            .w(px(3.))
                            .rounded(px(2.))
                            .bg(theme::accent()),
                    )
                })
                .when(!mail.from_address.is_empty(), |row| {
                    let address = mail.from_address.clone();
                    row.tooltip(move |window, cx| Tooltip::new(address.clone()).build(window, cx))
                })
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .when(unread, |line| line.child(dot(8.)))
                        .when(mail.flagged, |line| {
                            line.child(div().text_color(theme::accent_text()).child("⚑"))
                        })
                        .when(mail.has_attachments, |line| {
                            line.child(icon(IconName::Paperclip, 14., theme::text_soft()))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(14.))
                                .font_weight(if unread {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if unread {
                                    theme::text()
                                } else {
                                    theme::text_soft()
                                })
                                .child(mail.from_name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(if unread {
                                    theme::accent_text()
                                } else {
                                    theme::text_muted()
                                })
                                .child(time),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .when(unread, |line| line.font_weight(FontWeight::SEMIBOLD))
                        .text_color(if unread {
                            theme::text_strong()
                        } else {
                            theme::text_soft()
                        })
                        .child(subject),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(theme::text_muted())
                        .child(mail.preview.clone()),
                )
                .on_click(move |_, _, cx| {
                    state.update(cx, |state, cx| state.preview_mail(&mail_for_click, cx))
                })
        });
    container
        .child(
            div()
                .id(("mail-list", app.mail_filter as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().pb(px(8.)).children(rows)),
        )
        .into_any_element()
}

/// Main pane next to the list: the native preview, else a hint. Nothing of Outlook loads here.
pub fn pane(state: &Entity<AppState>, cx: &App) -> AnyElement {
    let app = state.read(cx);
    let contents = if let Some(editor) = &app.mailbox.composer {
        composer(state, editor, cx)
    } else {
        match app.mail_preview.as_ref() {
            Some(preview) => preview_pane(state, preview, cx).into_any_element(),
            None => empty_pane(state).into_any_element(),
        }
    };
    let status = if app.mailbox.busy || app.mailbox.download {
        Some("loading")
    } else {
        app.mailbox.status
    };
    v_flex()
        .size_full()
        .when_some(status, |panel, key| {
            panel.child(
                div()
                    .px(px(20.))
                    .py(px(6.))
                    .text_color(theme::accent_text())
                    .text_size(px(13.))
                    .child(if key == "loading" {
                        "…".into()
                    } else {
                        tr(key)
                    }),
            )
        })
        .child(div().flex_1().min_h_0().child(contents))
        .into_any_element()
}

fn action(
    state: &Entity<AppState>,
    id: impl Into<ElementId>,
    label: String,
    selected: bool,
    run: impl Fn(&mut AppState, &mut Window, &mut Context<AppState>) + 'static,
) -> Stateful<Div> {
    let state = state.clone();
    div()
        .id(id)
        .rounded(px(7.))
        .px(px(9.))
        .py(px(5.))
        .text_size(px(12.5))
        .cursor_pointer()
        .bg(theme::surface_raised())
        .text_color(theme::text())
        .when(selected, |button| {
            button.bg(theme::accent()).text_color(theme::on_accent())
        })
        .hover(|button| button.bg(theme::popup_hover()).text_color(theme::text()))
        .child(label)
        .on_click(move |_, window, cx| {
            state.update(cx, |app, cx| {
                if !app.mailbox.busy {
                    run(app, window, cx)
                }
            })
        })
}

fn composer(state: &Entity<AppState>, editor: &Editor, cx: &App) -> AnyElement {
    let busy = state.read(cx).mailbox.busy;
    let mut panel = v_flex()
        .gap(px(10.))
        .p(px(20.))
        .w_full()
        .text_color(theme::text());
    let toolbar = h_flex()
        .flex_wrap()
        .gap(px(6.))
        .child(action(
            state,
            "send",
            tr("common.send"),
            true,
            |app, _, cx| app.submit_mail(true, cx),
        ))
        .child(action(
            state,
            "save",
            tr("common.save"),
            false,
            |app, _, cx| app.submit_mail(false, cx),
        ))
        .child(action(
            state,
            "attach",
            tr("common.attach"),
            false,
            |app, _, cx| app.choose_mail_files(cx),
        ))
        .child(action(
            state,
            "cancel",
            tr("common.close"),
            false,
            |app, _, cx| {
                if let Some(editor) = app.mailbox.composer.as_mut() {
                    editor.discarding = !editor.discarding
                }
                mail_changed(cx)
            },
        ));
    panel = panel.child(toolbar);
    if editor.discarding {
        panel = panel.child(action(
            state,
            "discard",
            tr("mail.discard"),
            false,
            |app, _, cx| {
                app.mailbox.composer = None;
                app.mailbox.status = None;
                app.refresh_mail_messages(cx);
                mail_changed(cx)
            },
        ));
    }
    for (index, (field, key)) in editor
        .fields
        .iter()
        .zip(["mail.to", "mail.cc", "mail.bcc", "mail.subject"])
        .enumerate()
    {
        panel = panel.child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(div().w(px(94.)).text_size(px(13.)).child(tr(key)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(field).disabled(busy)),
                )
                .when(index < 3, |row| {
                    row.child(action(
                        state,
                        ("find-address", index),
                        tr("common.search"),
                        false,
                        move |app, _, cx| app.find_mail_recipient(index, cx),
                    ))
                }),
        );
        if let Some((i, original, matches)) = &editor.suggestions
            && *i == index
        {
            if matches.is_empty() {
                panel = panel.child(
                    div()
                        .text_size(px(13.))
                        .child(tr("composer.slash.no_results")),
                )
            }
            for (n, (name, address)) in matches.iter().enumerate() {
                let original = original.clone();
                let prefix = original
                    .rfind([',', ';'])
                    .map(|pos| &original[..=pos])
                    .unwrap_or_default();
                let replacement = format!(
                    "{}{}; ",
                    if prefix.is_empty() {
                        String::new()
                    } else {
                        format!("{prefix} ")
                    },
                    address
                );
                panel = panel.child(action(
                    state,
                    ("recipient", n),
                    format!("{name} · {address}"),
                    false,
                    move |app, window, cx| {
                        let Some(editor) = &mut app.mailbox.composer else {
                            return;
                        };
                        let input = &editor.fields[index];
                        if input.read(cx).value().as_ref() == original.as_str() {
                            input.update(cx, |field, cx| {
                                field.set_value(replacement.clone(), window, cx)
                            });
                        }
                        editor.suggestions = None;
                        mail_changed(cx);
                    },
                ));
            }
        }
    }
    panel = panel.child(Textarea::new(&editor.body).disabled(busy));
    for name in &editor.existing_files {
        panel = panel.child(
            h_flex()
                .gap(px(6.))
                .child(icon(IconName::Paperclip, 14., theme::text_soft()))
                .child(name.clone()),
        );
    }
    for (index, path) in editor.paths.iter().enumerate() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        panel = panel.child(action(
            state,
            ("mail-remove", index),
            format!("{name}  ×"),
            false,
            move |app, _, cx| {
                if let Some(editor) = &mut app.mailbox.composer
                    && index < editor.paths.len()
                {
                    editor.paths.remove(index);
                }
                mail_changed(cx)
            },
        ));
    }
    if !editor.draft.original_html.is_empty() {
        panel = panel.child(render_blocks(&editor.quote, "mail-quote", false, cx));
    }
    div()
        .id("mail-compose")
        .size_full()
        .overflow_y_scrollbar()
        .child(panel)
        .into_any_element()
}

fn preview_pane(state: &Entity<AppState>, preview: &MailPreview, cx: &App) -> Div {
    let app = state.read(cx);
    let row = app
        .mail_messages
        .iter()
        .find(|mail| mail.id == preview.id());
    let fallback_link = row.map(|mail| mail.web_link.clone());
    let (message, blocks, truncated) = match preview {
        MailPreview::Ready {
            message,
            blocks,
            truncated,
        } => (message, blocks, *truncated),
        MailPreview::Loading { .. } | MailPreview::Failed { .. } => {
            let failed = matches!(preview, MailPreview::Failed { .. });
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme::text_muted())
                        .child(if failed {
                            tr("mail.preview_failed")
                        } else {
                            tr("mail.loading_message")
                        }),
                )
                .when_some(row.filter(|_| failed), |pane, mail| {
                    let state = state.clone();
                    let mail = mail.clone();
                    pane.child(header_button(
                        "mail-preview-retry",
                        IconName::RefreshCw,
                        tr("mail.refresh"),
                        move |cx| state.update(cx, |app, cx| app.preview_mail(&mail, cx)),
                    ))
                })
                .when_some(fallback_link.filter(|_| failed), |pane, link| {
                    pane.child(open_in_outlook_button(state, link))
                });
        }
    };
    let received = message
        .received
        .map(|time| {
            let local = time.with_timezone(&Local);
            format!(
                "{}, {}",
                app_base::format::long_date_label(local.date_naive()),
                local.format(app_base::format::clock_format())
            )
        })
        .unwrap_or_default();
    let sender = if message.from_address.is_empty() || message.from_address == message.from_name {
        message.from_name.clone()
    } else {
        format!("{} <{}>", message.from_name, message.from_address)
    };
    let subject = if message.subject.is_empty() {
        tr("mail.no_subject")
    } else {
        message.subject.clone()
    };
    let recipients_line = |label: String, names: &[String]| {
        (!names.is_empty()).then(|| {
            div()
                .truncate()
                .text_size(px(12.5))
                .text_color(theme::text_muted())
                .child(format!("{label} {}", names.join(", ")))
        })
    };
    let header = v_flex()
        .flex_none()
        .px(px(24.))
        .pt(px(20.))
        .pb(px(14.))
        .gap(px(6.))
        .border_b_1()
        .border_color(theme::border())
        .child(
            h_flex()
                .gap(px(12.))
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(subject),
                )
                .when_some(row.filter(|_| !app.mode.read_only), |line, mail| {
                    let id = mail.id.clone();
                    if app.mail_read_pending.contains(&id) {
                        return line.child(icon(IconName::RefreshCw, 16., theme::text_muted()));
                    }
                    let state = state.clone();
                    let read = !mail.is_read;
                    line.child(header_button(
                        "mail-toggle-read",
                        if read {
                            IconName::CheckCheck
                        } else {
                            IconName::Mail
                        },
                        tr(if read {
                            "chat_menu.mark_read"
                        } else {
                            "chat_menu.mark_unread"
                        }),
                        move |cx| {
                            state.update(cx, |app, cx| {
                                app.mailbox.manual_read = true;
                                app.set_mail_read(&id, read, cx)
                            })
                        },
                    ))
                })
                .when(!message.web_link.is_empty(), |row| {
                    row.child(open_in_outlook_button(state, message.web_link.clone()))
                }),
        )
        .child(
            h_flex()
                .gap(px(12.))
                .items_center()
                .child(person_avatar(&app.directory, None, &message.from_name, 32.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::text())
                        .child(sender),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(received),
                ),
        )
        .when_some(
            row.filter(|mail| app.mail_read_failed.get(&mail.id) == Some(&!mail.is_read)),
            |header, mail| {
                let state = state.clone();
                let id = mail.id.clone();
                let read = !mail.is_read;
                header.child(
                    div()
                        .id("mail-retry-read")
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(theme::accent_text())
                        .child(format!(
                            "{}: {}",
                            tr(if read {
                                "chat_menu.mark_read"
                            } else {
                                "chat_menu.mark_unread"
                            }),
                            tr("shared_tab.failed_retry")
                        ))
                        .on_click(move |_, _, cx| {
                            state.update(cx, |app, cx| app.set_mail_read(&id, read, cx))
                        }),
                )
            },
        )
        .children(recipients_line(tr("mail.to"), &message.to))
        .children(recipients_line(tr("mail.cc"), &message.cc))
        .when_some(row.filter(|_| !app.mode.read_only), |header, mail| {
            let mut bar = h_flex().gap(px(5.)).flex_wrap();
            for (mode, key) in [
                (Compose::Reply, "message_menu.reply"),
                (Compose::ReplyAll, "mail.reply_all"),
                (Compose::Forward, "image_viewer.forward"),
                (Compose::Edit, "mail.edit"),
            ] {
                if mail.draft == (mode == Compose::Edit) {
                    bar = bar.child(action(
                        state,
                        key,
                        tr(key),
                        false,
                        move |app, window, cx| app.compose_mail(mode, window, cx),
                    ));
                }
            }
            let trash = app.mailbox.folder == 4 && app.mailbox.query.is_empty();
            let confirm = app.mailbox.confirm.as_deref() == Some(&mail.id);
            for (kind, key) in [
                (
                    Action::Flag(!mail.flagged),
                    if mail.flagged {
                        "mail.unflag"
                    } else {
                        "mail.flag"
                    },
                ),
                (Action::Archive, "mail.archive"),
                (
                    if trash { Action::Delete } else { Action::Trash },
                    if confirm {
                        "mail.permanent"
                    } else {
                        "common.delete"
                    },
                ),
            ] {
                if kind == Action::Archive
                    && app.mailbox.folder == 3
                    && app.mailbox.query.is_empty()
                {
                    continue;
                }
                let id = mail.id.clone();
                bar = bar.child(action(
                    state,
                    key,
                    tr(key),
                    confirm && kind == Action::Delete,
                    move |app, _, cx| {
                        if kind == Action::Delete && !confirm {
                            app.mailbox.confirm = Some(id.clone());
                            mail_changed(cx)
                        } else {
                            app.act_on_mail(&id, kind, cx)
                        }
                    },
                ))
            }
            if confirm {
                bar = bar.child(action(
                    state,
                    "no-delete",
                    tr("common.cancel"),
                    false,
                    |app, _, cx| {
                        app.mailbox.confirm = None;
                        mail_changed(cx)
                    },
                ))
            }
            header.child(bar)
        })
        .when(
            message.has_attachments
                && app.mailbox.files.is_empty()
                && app.mailbox.inline.is_empty(),
            |header| {
                header.child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(theme::text_soft())
                        .child(icon(IconName::Paperclip, 14., theme::text_soft()))
                        .child(tr("mail.attachments_in_outlook")),
                )
            },
        );
    let body = div()
        .id("mail-preview-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .child(
            div()
                .px(px(24.))
                .py(px(16.))
                .w_full()
                .min_w(px(0.))
                .text_size(px(14.))
                .text_color(theme::text())
                .children(app.mailbox.files.iter().enumerate().map(|(index, file)| {
                    let file = file.clone();
                    action(
                        state,
                        ("attachment", index),
                        format!("↓ {} · {} KiB", file.name, file.size.div_ceil(1024)),
                        false,
                        move |app, _, cx| app.download_mail_file(file.clone(), cx),
                    )
                }))
                .when(app.mailbox.inline.is_empty(), |body| {
                    body.child(render_blocks(blocks, "mail-preview", false, cx))
                })
                .children(app.mailbox.inline.iter().enumerate().map(|(index, part)| {
                    match part {
                        Part::Blocks(blocks) => {
                            render_blocks(blocks, &format!("mail-inline-{index}"), false, cx)
                        }
                        Part::Picture(image, w, h) => img(ImageSource::Image(image.clone()))
                            .w(px(*w))
                            .max_w_full()
                            .h(px(*h))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element(),
                    }
                }))
                .when(truncated, |body| {
                    body.child(
                        div()
                            .pt(px(16.))
                            .text_size(px(12.5))
                            .text_color(theme::text_muted())
                            .child(tr("mail.preview_truncated")),
                    )
                }),
        );
    v_flex().size_full().child(header).child(body)
}

fn open_in_outlook_button(state: &Entity<AppState>, link: String) -> Stateful<Div> {
    let state = state.clone();
    div()
        .id("mail-preview-open-outlook")
        .flex_none()
        .px(px(12.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .text_size(px(13.))
        .child(tr("mail.open_in_outlook"))
        .on_click(move |_, _, cx| open_link(&state, link.clone(), cx))
}

/// Hint next to the list before a message is picked.
fn empty_pane(state: &Entity<AppState>) -> Div {
    let hint = tr("mail.pick_message");
    let inbox = state.clone();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .child(icon(IconName::Mail, 40., theme::text_muted()))
        .child(
            div()
                .text_size(px(14.))
                .text_color(theme::text_muted())
                .child(hint),
        )
        .child(
            div()
                .id("mail-open-inbox")
                .px(px(14.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(theme::surface_raised())
                .cursor_pointer()
                .hover(|button| button.bg(theme::popup_hover()))
                .text_size(px(13.))
                .child(tr("mail.open_outlook"))
                .on_click(move |_, _, cx| open_link(&inbox, OUTLOOK_MAIL_URL.to_owned(), cx)),
        )
}
