use crate::{
    app_state::AppState,
    mail_preview::{cut_body, mail_body_fragment},
    mail_unread::mail_changed,
    render::{Block, layout_blocks, strip_image_placeholders},
    runtime,
};
use gpui_kit::{Context, Image, ImageFormat};
use graph::{
    Graph, MailMessage,
    mail_actions::{Attachment, file_url},
};
use std::{
    io::{Read, Write},
    path::Path,
    sync::Arc,
};
use teams_core::CalendarBodyPart;

pub enum Part {
    Blocks(Vec<Block>),
    Picture(Arc<Image>, f32, f32),
}

fn transfer_client() -> Result<reqwest::Client, ()> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|_| ())
}

pub(crate) async fn upload(graph: &Graph, id: &str, path: &Path) -> Result<(), ()> {
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(())?;
    let mut file = std::fs::File::open(path).map_err(|_| ())?;
    let meta = file.metadata().map_err(|_| ())?;
    let size = meta.len();
    if !meta.is_file() || !(1..=150 * 1024 * 1024).contains(&size) {
        return Err(());
    }
    if size < 3 * 1024 * 1024 {
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes).map_err(|_| ())?;
        return graph
            .attach_mail_file(id, name, &bytes)
            .await
            .map_err(|_| ());
    }
    let raw = graph
        .mail_upload_url(id, name, size)
        .await
        .map_err(|_| ())?;
    let url = url::Url::parse(&raw).map_err(|_| ())?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("outlook.office.com" | "outlook.office365.com" | "outlook.office.net")
        )
    {
        return Err(());
    }
    let client = transfer_client()?;
    let mut start = 0;
    while start < size {
        let end = (start + 10 * 320 * 1024).min(size);
        let mut bytes = vec![0; (end - start) as usize];
        file.read_exact(&mut bytes).map_err(|_| ())?;
        let response = client
            .put(url.clone())
            .header("Content-Type", "application/octet-stream")
            .header("Content-Range", format!("bytes {start}-{}/{size}", end - 1))
            .body(bytes)
            .send()
            .await
            .map_err(|_| ())?;
        if !response.status().is_success() || (end == size && response.status().as_u16() != 201) {
            return Err(());
        }
        start = end;
    }
    Ok(())
}

async fn download(graph: &Graph, id: &str, file: &Attachment, path: &Path) -> Result<(), ()> {
    let token = graph
        .mail_session()
        .map_err(|_| ())?
        .access_token(
            session::App::Teams,
            &session::Scope::graph("Mail.ReadWrite"),
            false,
        )
        .await
        .map_err(|_| ())?;
    let mut response = transfer_client()?
        .get(file_url(id, &file.id))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| ())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(());
    }
    let mut output = tempfile::NamedTempFile::new_in(path.parent().ok_or(())?).map_err(|_| ())?;
    let expected = response.content_length();
    let mut count = 0;
    while let Some(bytes) = response.chunk().await.map_err(|_| ())? {
        count += bytes.len() as u64;
        if count > 150 * 1024 * 1024 {
            return Err(());
        }
        output.write_all(&bytes).map_err(|_| ())?;
    }
    if expected.is_some_and(|len| len != count) {
        return Err(());
    }
    output.persist_noclobber(path).map_err(|_| ())?;
    Ok(())
}

fn picture(bytes: Vec<u8>) -> Option<(Arc<Image>, f32, f32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if u64::from(w) * u64::from(h) > 12_000_000 {
        return None;
    }
    let image = image::load_from_memory(&bytes).ok()?.thumbnail(1024, 768);
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let scale = (520. / w as f32).min(320. / h as f32).min(1.);
    Some((
        Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner())),
        w as f32 * scale,
        h as f32 * scale,
    ))
}

async fn parts(graph: &Graph, id: &str, html: &str, files: &mut Vec<Attachment>) -> Vec<Part> {
    let mut images = std::collections::HashMap::new();
    let mut budget = 4 * 1024 * 1024;
    let body = teams_core::calendar_body_parts(html);
    for file in files.iter().filter(|file| file.inline).take(12) {
        if file.size == 0 || file.size > budget {
            continue;
        }
        budget -= file.size;
        if let Ok((cid, bytes)) = graph.inline_mail_image(id, file).await
            && !cid.is_empty()
            && let Some(pic) = picture(bytes)
        {
            images.insert(format!("cid:{cid}").to_lowercase(), (file.id.clone(), pic));
        }
    }
    let mut result = Vec::new();
    let mut used = std::collections::HashSet::new();
    for part in body {
        match part {
            CalendarBodyPart::Content(spans) => result.push(Part::Blocks(
                strip_image_placeholders(layout_blocks(&spans)),
            )),
            CalendarBodyPart::Image { url, .. } => {
                if let Some((key, (img, w, h))) = images.get(&url.to_lowercase()) {
                    used.insert(key.clone());
                    result.push(Part::Picture(img.clone(), *w, *h))
                }
            }
        }
    }
    if used.is_empty() {
        return Vec::new();
    }
    files.retain(|f| !used.contains(&f.id));
    result
}

impl AppState {
    pub(crate) fn load_mail_files(&mut self, message: &MailMessage, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let id = message.id.clone();
        let seq = self.mailbox.preview_generation;
        let html = cut_body(mail_body_fragment(&message.body_html))
            .0
            .to_owned();
        let result = runtime::spawn(async move {
            let graph = engine.remote();
            let mut files = graph.mail_files(&id).await.ok()?;
            let inline = if html.to_ascii_lowercase().contains("cid:") {
                parts(graph, &id, &html, &mut files).await
            } else {
                vec![]
            };
            Some((files, inline))
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |app, cx| {
                if app.mailbox.preview_generation != seq {
                    return;
                }
                if let Ok(Some((files, inline))) = result {
                    app.mailbox.files = files;
                    app.mailbox.inline = inline;
                } else {
                    app.mailbox.status = Some("mail.failed")
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }
    pub fn download_mail_file(&mut self, file: Attachment, cx: &mut Context<Self>) {
        if self.mailbox.download || self.mode.demo {
            return;
        }
        let (Some(engine), Some(preview)) = (self.engine.clone(), self.mail_preview.as_ref())
        else {
            return;
        };
        let id = preview.id().to_owned();
        let name = file
            .name
            .replace(['/', '\\', ':'], "_")
            .trim_start_matches('.')
            .to_string();
        let picker =
            cx.prompt_for_new_path(&app_base::downloads::downloads_directory(), Some(&name));
        self.mailbox.download = true;
        mail_changed(cx);
        cx.spawn(async move |this, cx| {
            let status = if let Ok(Ok(Some(target))) = picker.await {
                let result =
                    runtime::spawn(
                        async move { download(engine.remote(), &id, &file, &target).await },
                    );
                Some(if matches!(result.await, Ok(Ok(()))) {
                    "common.done"
                } else {
                    "mail.failed"
                })
            } else {
                None
            };
            this.update(cx, |app, cx| {
                app.mailbox.download = false;
                app.mailbox.status = status;
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }
}
