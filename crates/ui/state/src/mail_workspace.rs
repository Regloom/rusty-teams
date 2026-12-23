use crate::{
    app_state::AppState,
    mail_preview::{MailPreview, mail_body_fragment},
    mail_unread::{MailFilter, mail_changed},
    runtime,
};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::{App, AppContext, Context, Entity, PathPromptOptions, Window};
use graph::mail_actions::MailFolder;
pub use graph::mail_actions::{Action, Attachment, Compose, Draft};
use graph::{InboxMail, MailMessage, mail_actions::MailPage};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const FOLDERS: [&str; 6] = [
    "inbox",
    "sentitems",
    "drafts",
    "archive",
    "deleteditems",
    "junkemail",
];

#[derive(Default)]
pub struct Mailbox {
    pub tree: FolderTree,
    pub folders_collapsed: bool,
    pub folder: usize,
    pub query: String,
    pub search: Option<Entity<InputState>>,
    pub next: Option<String>,
    pub loading: bool,
    pub cached: Vec<MailMessage>,
    pub composer: Option<Editor>,
    pub busy: bool,
    pub confirm: Option<String>,
    pub status: Option<&'static str>,
    pub files: Vec<Attachment>,
    pub inline: Vec<crate::mail_files::Part>,
    pub download: bool,
    pub preview_generation: u64,
    pub manual_read: bool,
    demo_folders: std::collections::HashMap<usize, Vec<InboxMail>>,
    demo_drafts: std::collections::HashMap<String, Draft>,
}

pub struct FolderTree {
    pub nodes: Vec<MailFolder>,
    children: HashMap<Option<usize>, Vec<usize>>,
    pub expanded: HashSet<usize>,
    pub pending: HashSet<Option<usize>>,
    standard_ids: Vec<String>,
}

impl Default for FolderTree {
    fn default() -> Self {
        Self {
            nodes: FOLDERS
                .iter()
                .map(|name| MailFolder {
                    id: name.to_string(),
                    ..Default::default()
                })
                .collect(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            pending: HashSet::new(),
            standard_ids: vec![],
        }
    }
}

impl FolderTree {
    pub(crate) fn loaded(&self) -> bool {
        self.children.contains_key(&None)
    }

    // Use stable slots so a refresh cannot change which mailbox an open message belongs to.
    fn replace(&mut self, parent: Option<usize>, folders: Vec<MailFolder>) {
        let mut children = Vec::new();
        for mut folder in folders {
            let standard = self.standard_ids.iter().position(|id| id == &folder.id);
            let index = standard
                .or_else(|| self.nodes.iter().position(|n| n.id == folder.id))
                .unwrap_or(self.nodes.len());
            if let Some(i) = standard {
                folder.id = FOLDERS[i].to_owned();
            }
            if !folder.has_children {
                self.expanded.remove(&index);
            }
            if index == self.nodes.len() {
                self.nodes.push(folder)
            } else {
                self.nodes[index] = folder
            }
            children.push(index);
        }
        if parent.is_none() {
            children.sort_by_key(|i| [0, 2, 1, 4, 5, 3].iter().position(|x| x == i).unwrap_or(6));
        }
        self.children.insert(parent, children);
    }

    pub fn visible(&self) -> Vec<(usize, usize)> {
        let mut stack: Vec<_> = self
            .children
            .get(&None)
            .map(Vec::as_slice)
            .unwrap_or(&[0, 2, 1, 4, 5, 3])
            .iter()
            .rev()
            .map(|i| (*i, 0))
            .collect();
        let mut seen = HashSet::new();
        let mut rows = vec![];
        while let Some((i, depth)) = stack.pop() {
            if !seen.insert(i) {
                continue;
            }
            rows.push((i, depth));
            if self.expanded.contains(&i)
                && let Some(children) = self.children.get(&Some(i))
            {
                stack.extend(children.iter().rev().map(|child| (*child, depth + 1)));
            }
        }
        rows
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    #[test]
    fn mail_folders_keep_selection_when_nested_folders_reorder() {
        let mut tree = FolderTree::default();
        tree.standard_ids = vec!["root".into()];
        let folder = |id: &str| MailFolder {
            id: id.into(),
            name: "Same name".into(),
            has_children: true,
            unread: 2,
        };
        tree.replace(None, vec![folder("root")]);
        tree.replace(Some(0), vec![folder("a"), folder("b")]);
        tree.replace(Some(6), vec![folder("c")]);
        assert_eq!(tree.visible(), vec![(0, 0)]);
        tree.expanded.extend([0, 6]);
        assert_eq!(tree.visible(), vec![(0, 0), (6, 1), (8, 2), (7, 1)]);
        tree.replace(Some(0), vec![folder("b"), folder("a")]);
        assert_eq!(tree.visible(), vec![(0, 0), (7, 1), (6, 1), (8, 2)]);
        assert_eq!(tree.nodes[8].id, "c");
    }
}

pub struct Editor {
    pub fields: Vec<Entity<InputState>>,
    pub body: Entity<TextareaState>,
    pub draft: Draft,
    pub paths: Vec<PathBuf>,
    pub discarding: bool,
    pub quote: Vec<crate::render::Block>,
    pub existing_files: Vec<String>,
    pub suggestions: Option<(usize, String, Vec<(String, String)>)>,
}

impl Editor {
    fn new(mut draft: Draft, window: &mut Window, cx: &mut Context<AppState>) -> Self {
        draft.original_html = mail_body_fragment(&draft.original_html).to_owned();
        let fields = [&draft.to, &draft.cc, &draft.bcc, &draft.subject]
            .into_iter()
            .map(|s| cx.new(|cx| InputState::new(window, cx).default_value(s.clone())))
            .collect();
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 16)
                .default_value(draft.text.clone())
        });
        let quote = crate::mail_preview::mail_blocks(&draft.original_html).0;
        Self {
            fields,
            body,
            draft,
            paths: Vec::new(),
            discarding: false,
            quote,
            existing_files: vec![],
            suggestions: None,
        }
    }
    fn snapshot(&self, cx: &App) -> Draft {
        let value = |i: usize| self.fields[i].read(cx).value().to_string();
        Draft {
            to: value(0),
            cc: value(1),
            bcc: value(2),
            subject: value(3),
            text: self.body.read(cx).value().to_string(),
            ..self.draft.clone()
        }
    }
}

impl AppState {
    pub fn toggle_mail_children(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.mailbox.tree.expanded.remove(&index) {
            self.mailbox.tree.expanded.insert(index);
            self.load_folder_branch(Some(index), cx);
        }
        mail_changed(cx);
    }

    pub fn refresh_mail_folders(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            self.mailbox.tree.nodes[0].has_children = true;
            self.mailbox.tree.replace(
                Some(0),
                vec![MailFolder {
                    id: "demo-alerts".into(),
                    name: "Alerts".into(),
                    ..Default::default()
                }],
            );
            return;
        }
        self.load_folder_branch(None, cx);
        for i in self.mailbox.tree.expanded.clone() {
            self.load_folder_branch(Some(i), cx)
        }
    }

    fn load_folder_branch(&mut self, parent: Option<usize>, cx: &mut Context<Self>) {
        if self.mode.demo || !self.mail_native_view {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let tree = &mut self.mailbox.tree;
        if !tree.pending.insert(parent) {
            return;
        }
        let lookup = parent.is_none() && tree.standard_ids.is_empty();
        let id = parent.map(|i| tree.nodes[i].id.clone());
        let job = runtime::spawn(async move {
            let graph = engine.remote();
            let ids = if lookup {
                Some(graph.standard_mail_ids(&FOLDERS).await?)
            } else {
                None
            };
            let folders = graph.mail_folders(id.as_deref()).await?;
            Ok::<_, graph::Error>((ids, folders))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |app, cx| {
                let tree = &mut app.mailbox.tree;
                tree.pending.remove(&parent);
                if let Ok(Ok((ids, folders))) = result {
                    if let Some(ids) = ids {
                        tree.standard_ids = ids
                    }
                    if parent.is_some() || !folders.is_empty() {
                        tree.replace(parent, folders)
                    }
                } else {
                    if let Some(i) = parent {
                        tree.expanded.remove(&i);
                    }
                    app.mailbox.status = Some("mail.list_failed");
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn mail_search_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mailbox.search.is_some() {
            self.mailbox.search = None;
            if !self.mailbox.query.is_empty() {
                self.select_mail_folder(self.mailbox.folder, String::new(), cx)
            }
        } else {
            let input = cx.new(|cx| InputState::new(window, cx));
            input.update(cx, |input, cx| input.focus(window, cx));
            self.mailbox.search = Some(input);
        }
        mail_changed(cx);
    }

    pub fn select_mail_folder(&mut self, folder: usize, query: String, cx: &mut Context<Self>) {
        if self.mailbox.busy || folder >= self.mailbox.tree.nodes.len() {
            return;
        }
        if self.mode.demo && self.mailbox.query.is_empty() {
            self.mailbox
                .demo_folders
                .insert(self.mailbox.folder, self.mail_messages.clone());
        }
        self.mailbox.folder = folder;
        self.mailbox.query = query;
        self.mailbox.next = None;
        self.mailbox.cached.clear();
        self.mailbox.confirm = None;
        self.mailbox.status = None;
        self.mailbox.preview_generation += 1;
        self.mail_preview = None;
        self.mail_filter = MailFilter::All;
        self.mail_messages.clear();
        self.mail_messages_loaded = false;
        self.mail_messages_failed = false;
        self.mail_list_generation += 1;
        self.mailbox.loading = false;
        if self.mode.demo {
            self.mail_messages = if self.mailbox.query.is_empty() {
                self.mailbox
                    .demo_folders
                    .get(&folder)
                    .cloned()
                    .unwrap_or_default()
            } else {
                let query = self.mailbox.query.to_lowercase();
                self.mailbox
                    .demo_folders
                    .values()
                    .flatten()
                    .filter(|row| {
                        [&row.subject, &row.preview, &row.from_name]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&query))
                    })
                    .cloned()
                    .collect()
            };
            self.mail_messages_loaded = true;
        } else {
            self.refresh_mail_messages(cx)
        }
        mail_changed(cx);
    }

    pub fn load_mail_page(&mut self, more: bool, cx: &mut Context<Self>) {
        if self.mode.demo || !self.mail_in_rail || !self.mail_native_view || self.mailbox.loading {
            return;
        }
        let folder = self.mailbox.tree.nodes[self.mailbox.folder].id.clone();
        let query = self.mailbox.query.clone();
        let next = if more {
            let Some(link) = self.mailbox.next.clone() else {
                return;
            };
            Some(link)
        } else {
            None
        };
        let key = format!("mail.page.v1.{folder}");
        let standard = self.mailbox.folder < FOLDERS.len();
        if standard
            && query.is_empty()
            && !more
            && !self.mail_messages_loaded
            && let Some(page) = self
                .store
                .meta(&key)
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<MailPage>(&s).ok())
        {
            self.mail_messages = page.rows;
            self.mailbox.cached = page.messages;
            self.mail_messages_loaded = true;
        }
        let Some(engine) = self.engine.clone() else {
            mail_changed(cx);
            return;
        };
        self.mail_list_generation += 1;
        let seq = self.mail_list_generation;
        self.mailbox.loading = true;
        let cache =
            standard && query.is_empty() && !more && engine.remote().session().tenant().is_none();
        let result = runtime::spawn(async move {
            let mut page = engine
                .remote()
                .mail_page(&folder, &query, next.as_deref())
                .await?;
            let mut budget = 8 * 1024 * 1024;
            page.messages.retain(|m| {
                if m.body_html.len() > budget {
                    return false;
                }
                budget -= m.body_html.len();
                true
            });
            let json = if cache {
                serde_json::to_string(&page).ok()
            } else {
                None
            };
            Ok::<_, graph::Error>((page, json))
        });
        cx.spawn(async move |this, cx| {
            let page = result.await.ok().and_then(Result::ok);
            this.update(cx, |app, cx| {
                if app.mail_list_generation != seq {
                    return;
                }
                app.mailbox.loading = false;
                app.mail_messages_loaded = true;
                app.mail_messages_failed = page.is_none();
                if let Some((page, json)) = page {
                    if !more {
                        if let Some(json) = json {
                            let _ = app.store.set_meta(&key, &json);
                        }
                        app.mail_messages.clear();
                        app.mailbox.cached.clear();
                    }
                    app.mailbox.next = page.next;
                    for row in page.rows {
                        if !app.mail_messages.iter().any(|m| m.id == row.id) {
                            app.mail_messages.push(row)
                        }
                    }
                    if !more {
                        app.mailbox.cached = page.messages;
                    }
                    app.mail_read_failed.retain(|id, target| {
                        app.mail_messages
                            .iter()
                            .any(|m| m.id == *id && m.is_read != *target)
                    });
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
        mail_changed(cx);
    }

    pub fn act_on_mail(&mut self, id: &str, action: Action, cx: &mut Context<Self>) {
        if self.mode.read_only
            || self.mailbox.busy
            || self.mail_read_pending.contains(id)
            || self.mail_preview.as_ref().map(MailPreview::id) != Some(id)
        {
            return;
        }
        let Some(mail) = self.mail_messages.iter().find(|m| m.id == id).cloned() else {
            return;
        };
        if action == Action::Delete
            && (self.mailbox.folder != 4
                || !self.mailbox.query.is_empty()
                || self.mailbox.confirm.as_deref() != Some(id))
        {
            return;
        }
        self.mailbox.confirm = None;
        self.mailbox.busy = true;
        self.mailbox.status = None;
        mail_changed(cx);
        let engine = self.engine.clone();
        let demo = self.mode.demo;
        let result = runtime::spawn(async move {
            let ok = if demo {
                true
            } else if let Some(engine) = engine {
                engine.remote().mail_action(&mail, action).await.is_ok()
            } else {
                false
            };
            (mail, ok)
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |app, cx| {
                app.mailbox.busy = false;
                if let Ok((mut mail, true)) = result {
                    app.mail_list_generation += 1;
                    app.mailbox.loading = false;
                    if let Action::Flag(value) = action {
                        if let Some(row) = app.mail_messages.iter_mut().find(|m| m.id == mail.id) {
                            row.flagged = value
                        }
                    } else {
                        app.mail_messages.retain(|row| row.id != mail.id);
                        app.mailbox.next = None;
                        app.mail_preview = None;
                        app.mailbox.preview_generation += 1;
                        if demo && action != Action::Delete {
                            let dest = if action == Action::Archive { 3 } else { 4 };
                            mail.parent = FOLDERS[dest].into();
                            app.mailbox.demo_folders.entry(dest).or_default().push(mail);
                        }
                    }
                    if !demo {
                        for (index, folder) in FOLDERS.iter().enumerate() {
                            if index == app.mailbox.folder
                                || !app.mailbox.query.is_empty()
                                || (action == Action::Archive && index == 3)
                                || (action == Action::Trash && index == 4)
                            {
                                let _ = app.store.set_meta(&format!("mail.page.v1.{folder}"), "");
                            }
                        }
                        app.refresh_mail_messages(cx);
                        app.refresh_mail_unread(cx);
                        app.refresh_mail_folders(cx);
                    }
                } else {
                    app.mailbox.status = Some("mail.failed")
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn compose_mail(&mut self, mode: Compose, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode.read_only || self.mailbox.busy || self.mailbox.composer.is_some() {
            return;
        }
        self.mailbox.status = None;
        if mode == Compose::New {
            self.mailbox.composer = Some(Editor::new(Draft::default(), window, cx));
            mail_changed(cx);
            return;
        }
        let Some(MailPreview::Ready { message, .. }) = &self.mail_preview else {
            return;
        };
        if self.mode.demo {
            let draft = if mode == Compose::Edit {
                self.mailbox
                    .demo_drafts
                    .get(&message.id)
                    .cloned()
                    .unwrap_or_default()
            } else {
                let forward = mode == Compose::Forward;
                Draft {
                    subject: format!("{}: {}", if forward { "Fw" } else { "Re" }, message.subject),
                    to: if forward {
                        String::new()
                    } else {
                        "sender@example.test".into()
                    },
                    original_html: message.body_html.clone(),
                    ..Default::default()
                }
            };
            self.mailbox.composer = Some(Editor::new(draft, window, cx));
            mail_changed(cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.mailbox.status = Some("mail.failed");
            mail_changed(cx);
            return;
        };
        let id = message.id.clone();
        self.mailbox.busy = true;
        mail_changed(cx);
        let result = runtime::spawn(async move {
            let draft = engine.remote().prepare_mail(&id, mode).await?;
            let files = engine.remote().mail_files(&draft.id).await?;
            Ok::<_, graph::Error>((draft, files))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |app, window, cx| {
                app.mailbox.busy = false;
                if let Ok(Ok((mut draft, files))) = result {
                    if mode == Compose::Edit {
                        let body = mail_body_fragment(&draft.original_html);
                        let stop = body
                            .find("id=\"divRplyFwdMsg\"")
                            .and_then(|i| body[..i].rfind('<'))
                            .unwrap_or(body.len());
                        let (editable, quote) = body.split_at(stop);
                        let lower = editable.to_ascii_lowercase();
                        if ![
                            "<img",
                            "<a ",
                            "<table",
                            "<ul",
                            "<ol",
                            "<blockquote",
                            "<strong",
                            "<b>",
                            "<i>",
                        ]
                        .iter()
                        .any(|tag| lower.contains(tag))
                        {
                            draft.text =
                                teams_core::Draft::from_spans(&teams_core::html_to_spans(editable))
                                    .plain_text();
                            draft.original_html = quote.to_owned();
                        }
                    }
                    let mut editor = Editor::new(draft, window, cx);
                    editor.existing_files = files
                        .into_iter()
                        .filter(|f| !f.inline)
                        .map(|f| f.name)
                        .collect();
                    app.mailbox.composer = Some(editor);
                } else {
                    app.mailbox.status = Some("mail.failed")
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn find_mail_recipient(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.mailbox.composer else {
            return;
        };
        if index >= 3 || self.mailbox.busy {
            return;
        }
        let input = editor.fields[index].clone();
        let value = input.read(cx).value().to_string();
        let query = value
            .rsplit([',', ';'])
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        editor.suggestions = None;
        self.mailbox.status = None;
        mail_changed(cx);
        if query.is_empty() {
            return;
        }
        if self.mode.demo {
            let matches = self
                .mail_messages
                .iter()
                .filter(|m| {
                    !m.from_address.is_empty()
                        && format!("{} {}", m.from_name, m.from_address)
                            .to_lowercase()
                            .contains(&query.to_lowercase())
                })
                .take(5)
                .map(|m| (m.from_name.clone(), m.from_address.clone()))
                .collect();
            editor.suggestions = Some((index, value, matches));
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.mailbox.status = Some("mail.offline");
            return;
        };
        let task = runtime::spawn(async move {
            let graph = graph::Graph::new(engine.remote().mail_session()?.clone());
            graph.search_people(&query).await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |app, cx| {
                let Some(editor) = &mut app.mailbox.composer else {
                    return;
                };
                if editor.fields[index] != input
                    || input.read(cx).value().as_ref() != value.as_str()
                {
                    return;
                }
                if let Ok(Ok(users)) = result {
                    let matches = users
                        .into_iter()
                        .filter_map(|u| {
                            let address =
                                u.mail.filter(|s| !s.is_empty()).or(u.user_principal_name)?;
                            if address.contains([';', ',']) || address.contains("#EXT#") {
                                return None;
                            }
                            Some((u.display_name.unwrap_or_default(), address))
                        })
                        .take(5)
                        .collect();
                    editor.suggestions = Some((index, value, matches));
                } else {
                    app.mailbox.status = Some("mail.failed")
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn choose_mail_files(&mut self, cx: &mut Context<Self>) {
        if self.mode.read_only || self.mailbox.busy || self.mailbox.composer.is_none() {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        self.mailbox.busy = true;
        mail_changed(cx);
        cx.spawn(async move |this, cx| {
            let paths = picker.await;
            this.update(cx, |app, cx| {
                app.mailbox.busy = false;
                if let (Some(editor), Ok(Ok(Some(paths)))) = (&mut app.mailbox.composer, paths) {
                    for path in paths {
                        if !editor.paths.contains(&path) {
                            editor.paths.push(path)
                        }
                    }
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn submit_mail(&mut self, send: bool, cx: &mut Context<Self>) {
        if self.mode.read_only || self.mailbox.busy {
            return;
        }
        let Some(editor) = &self.mailbox.composer else {
            return;
        };
        let mut draft = editor.snapshot(cx);
        if !draft.valid(send) {
            self.mailbox.status = Some("mail.invalid");
            mail_changed(cx);
            return;
        }
        let paths = editor.paths.clone();
        self.mailbox.status = None;
        self.mailbox.busy = true;
        mail_changed(cx);
        let engine = self.engine.clone();
        let demo = self.mode.demo;
        let result = runtime::spawn(async move {
            let mut uploaded = 0;
            let done: Result<(), ()> = async {
                if demo {
                    if draft.id.is_empty() {
                        draft.id = format!("demo-{}", uuid::Uuid::new_v4())
                    }
                    return Ok(());
                }
                let graph = engine.as_ref().ok_or(())?.remote();
                draft.id = graph.save_mail(&draft).await.map_err(|_| ())?;
                for path in paths {
                    crate::mail_files::upload(graph, &draft.id, &path).await?;
                    uploaded += 1;
                }
                if send {
                    graph.send_mail_draft(&draft.id).await.map_err(|_| ())?
                }
                Ok(())
            }
            .await;
            (draft, uploaded, done.is_ok())
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |app, cx| {
                app.mailbox.busy = false;
                match result {
                    Ok((draft, _, true)) => {
                        if demo {
                            let dest = if send { 1 } else { 2 };
                            let row = InboxMail {
                                id: draft.id.clone(),
                                subject: draft.subject.clone(),
                                from_name: draft.to.clone(),
                                from_address: draft.to.clone(),
                                received: Some(chrono::Utc::now()),
                                preview: draft.text.clone(),
                                is_read: true,
                                flagged: false,
                                draft: !send,
                                parent: FOLDERS[dest].into(),
                                has_attachments: false,
                                web_link: String::new(),
                            };
                            app.mail_messages.retain(|m| m.id != draft.id);
                            for rows in app.mailbox.demo_folders.values_mut() {
                                rows.retain(|m| m.id != draft.id)
                            }
                            if app.mailbox.folder == dest {
                                app.mail_messages.insert(0, row)
                            } else {
                                app.mailbox
                                    .demo_folders
                                    .entry(dest)
                                    .or_default()
                                    .insert(0, row)
                            }
                            app.mailbox.demo_drafts.insert(draft.id.clone(), draft);
                        }
                        app.mailbox.composer = None;
                        app.mailbox.preview_generation += 1;
                        app.mail_list_generation += 1;
                        app.mailbox.loading = false;
                        if !demo {
                            let _ = app.store.set_meta("mail.page.v1.drafts", "");
                        }
                        app.mail_preview = None;
                        app.mailbox.status = Some(if send { "mail.sent" } else { "mail.saved" });
                        app.refresh_mail_messages(cx);
                    }
                    failed => {
                        if let (Ok((draft, uploaded, _)), Some(editor)) =
                            (failed, &mut app.mailbox.composer)
                        {
                            editor.draft.id = draft.id;
                            for path in editor.paths.drain(..uploaded) {
                                editor.existing_files.push(
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                );
                            }
                        }
                        app.mailbox.status = Some("mail.failed")
                    }
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }
}
