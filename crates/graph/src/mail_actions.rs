use crate::mail::{
    MAIL_SCOPE, parse_inbox_messages, parse_mail_message, text_to_html, unexpected_shape,
};
use crate::{Error, Graph, InboxMail, MailMessage, Result, urls};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use session::{GRAPH, Method, Scope, Session};

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct MailPage {
    pub rows: Vec<InboxMail>,
    pub messages: Vec<MailMessage>,
    pub next: Option<String>,
}

#[derive(Clone, Default)]
pub struct Draft {
    pub id: String,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub text: String,
    pub original_html: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Compose {
    New,
    Reply,
    ReplyAll,
    Forward,
    Edit,
}

#[derive(Clone)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub inline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Archive,
    Trash,
    Delete,
    Flag(bool),
}

fn addresses(field: &str) -> impl Iterator<Item = &str> {
    field
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl Draft {
    pub fn valid(&self, send: bool) -> bool {
        let mut all = [&self.to, &self.cc, &self.bcc]
            .into_iter()
            .flat_map(|s| addresses(s))
            .peekable();
        (!send || all.peek().is_some())
            && all.all(|address| {
                address.split_once('@').is_some_and(|(user, host)| {
                    !user.is_empty() && !host.is_empty() && !host.contains('@')
                }) && !address.contains(char::is_whitespace)
            })
    }

    fn payload(&self) -> Value {
        let recipients = |field: &str| {
            addresses(field)
                .map(|address| json!({"emailAddress":{"address":address}}))
                .collect::<Vec<_>>()
        };
        let mut html = format!("<div>{}</div>", text_to_html(&self.text));
        html.push_str(&self.original_html);
        json!({"subject":self.subject,"toRecipients":recipients(&self.to),"ccRecipients":recipients(&self.cc),
            "bccRecipients":recipients(&self.bcc),"body":{"contentType":"HTML","content":html}})
    }
}

fn next_link(body: &Value) -> Result<Option<String>> {
    let Some(next) = body["@odata.nextLink"].as_str() else {
        return Ok(None);
    };
    if !next.starts_with("https://graph.microsoft.com/v1.0/me/") {
        return Err(Error::ForeignNextLink);
    }
    Ok(Some(next.to_owned()))
}

#[derive(Clone, Debug, Default)]
pub struct MailFolder {
    pub id: String,
    pub name: String,
    pub unread: u32,
    pub has_children: bool,
}

impl Graph {
    // Graph v1 returns localized names. Identify standard folders by ID, never by label.
    pub async fn standard_mail_ids(&self, names: &[&str]) -> Result<Vec<String>> {
        let requests = names
            .iter()
            .map(|name| {
                session::Request::get(format!(
                    "{GRAPH}/v1.0/me/mailFolders/{}?$select=id",
                    urls::segment(name)
                ))
            })
            .collect::<Vec<_>>();
        let responses = self
            .mail_session()?
            .batch(&requests, &Scope::graph(MAIL_SCOPE))
            .await?;
        Ok(responses
            .into_iter()
            .map(|response| response.body["id"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    pub async fn mail_folders(&self, parent: Option<&str>) -> Result<Vec<MailFolder>> {
        let path = parent
            .map(|id| format!("/{}/childFolders", urls::segment(id)))
            .unwrap_or_default();
        let mut url = format!(
            "{GRAPH}/v1.0/me/mailFolders{path}?$top=100&$select=id,displayName,childFolderCount,unreadItemCount"
        );
        let mut folders = Vec::new();
        let mut seen = std::collections::HashSet::new();
        loop {
            if !seen.insert(url.clone()) {
                return Err(unexpected_shape(&url));
            }
            let data = self.mail_get(&url).await?;
            for row in data["value"]
                .as_array()
                .ok_or_else(|| unexpected_shape(&url))?
            {
                let Some(id) = row["id"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(name) = row["displayName"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                folders.push(MailFolder {
                    id: id.into(),
                    name: name.into(),
                    unread: row["unreadItemCount"].as_u64().unwrap_or(0) as u32,
                    has_children: row["childFolderCount"].as_u64().unwrap_or(0) > 0,
                });
            }
            let Some(next) = next_link(&data)? else { break };
            url = next;
        }
        Ok(folders)
    }

    pub async fn inline_mail_image(
        &self,
        id: &str,
        file: &Attachment,
    ) -> Result<(String, Vec<u8>)> {
        if !file.inline || file.size == 0 || file.size > 4 * 1024 * 1024 {
            return Err(Error::Download("Inline image size".into()));
        }
        let url = format!(
            "{}/attachments/{}",
            urls::mail_message(id),
            urls::segment(&file.id)
        );
        let data = self.mail_get(&url).await?;
        let cid = data["contentId"]
            .as_str()
            .ok_or_else(|| unexpected_shape(&url))?
            .trim_matches(['<', '>'])
            .to_owned();
        let bytes = STANDARD
            .decode(
                data["contentBytes"]
                    .as_str()
                    .ok_or_else(|| unexpected_shape(&url))?,
            )
            .map_err(|_| unexpected_shape(&url))?;
        Ok((cid, bytes))
    }
    pub fn mail_session(&self) -> Result<&Session> {
        self.drive_session(self.has_home_drive())
    }

    pub(crate) async fn mail_get(&self, url: &str) -> Result<Value> {
        self.mail_request(Method::Get, url, None).await
    }

    async fn mail_request(&self, method: Method, url: &str, data: Option<Value>) -> Result<Value> {
        let scope = if method == Method::Post && url.ends_with("/send") {
            "Mail.Send"
        } else {
            MAIL_SCOPE
        };
        Ok(self
            .mail_session()?
            .request(method, url, &Scope::graph(scope), data)
            .await?
            .body)
    }

    pub async fn mail_page(
        &self,
        folder: &str,
        query: &str,
        next: Option<&str>,
    ) -> Result<MailPage> {
        let url = if let Some(next) = next {
            if !next.starts_with("https://graph.microsoft.com/v1.0/me/") {
                return Err(Error::ForeignNextLink);
            }
            next.to_owned()
        } else if query.is_empty() {
            urls::inbox_messages(50).replace("/inbox/", &format!("/{}/", urls::segment(folder)))
        } else {
            let fields = urls::inbox_messages(50);
            let select = fields.split_once("$select=").unwrap().1;
            let term = urls::segment(&query.replace(['"', '\\'], " "));
            format!("{GRAPH}/v1.0/me/messages?$search=%22{term}%22&$top=50&$select={select}")
        };
        let data = self.mail_get(&url).await?;
        let list = data["value"]
            .as_array()
            .ok_or_else(|| unexpected_shape(&url))?;
        Ok(MailPage {
            rows: parse_inbox_messages(&data),
            messages: list.iter().filter_map(parse_mail_message).collect(),
            next: next_link(&data)?,
        })
    }

    pub async fn mail_action(&self, mail: &InboxMail, action: Action) -> Result<()> {
        let url = urls::mail_message(&mail.id);
        match action {
            Action::Flag(flag) => {
                let status = if flag { "flagged" } else { "notFlagged" };
                self.mail_request(
                    Method::Patch,
                    &url,
                    Some(json!({"flag":{"flagStatus":status}})),
                )
                .await?;
            }
            Action::Delete => {
                let folder = self
                    .mail_get(&format!(
                        "{GRAPH}/v1.0/me/mailFolders/deleteditems?$select=id"
                    ))
                    .await?;
                let current = self
                    .mail_get(&format!("{url}?$select=parentFolderId"))
                    .await?;
                if mail.parent.is_empty()
                    || folder["id"] != mail.parent
                    || current["parentFolderId"] != mail.parent
                {
                    return Err(unexpected_shape(&url));
                }
                self.mail_request(Method::Delete, &url, None).await?;
            }
            Action::Archive | Action::Trash => {
                let destination = if action == Action::Archive {
                    "archive"
                } else {
                    "deleteditems"
                };
                self.mail_request(
                    Method::Post,
                    &format!("{url}/move"),
                    Some(json!({"destinationId":destination})),
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn prepare_mail(&self, id: &str, mode: Compose) -> Result<Draft> {
        let base = urls::mail_message(id);
        let action = match mode {
            Compose::New => return Ok(Draft::default()),
            Compose::Reply => "createReply",
            Compose::ReplyAll => "createReplyAll",
            Compose::Forward => "createForward",
            Compose::Edit => "",
        };
        let data = if mode == Compose::Edit {
            self.mail_get(&base).await?
        } else {
            self.mail_request(Method::Post, &format!("{base}/{action}"), Some(json!({})))
                .await?
        };
        if data["isDraft"] != true {
            return Err(unexpected_shape(&base));
        }
        let mail = parse_mail_message(&data).ok_or_else(|| unexpected_shape(&base))?;
        let field = |name: &str| {
            data[name]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.pointer("/emailAddress/address")?.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        };
        Ok(Draft {
            id: mail.id,
            subject: mail.subject,
            to: field("toRecipients"),
            cc: field("ccRecipients"),
            bcc: field("bccRecipients"),
            text: String::new(),
            original_html: mail.body_html,
        })
    }

    pub async fn save_mail(&self, draft: &Draft) -> Result<String> {
        if !draft.valid(false) {
            return Err(Error::Upload("Invalid recipient".into()));
        }
        if draft.id.is_empty() {
            let url = format!("{GRAPH}/v1.0/me/messages");
            let data = self
                .mail_request(Method::Post, &url, Some(draft.payload()))
                .await?;
            return data["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| unexpected_shape(&url));
        }
        self.mail_request(
            Method::Patch,
            &urls::mail_message(&draft.id),
            Some(draft.payload()),
        )
        .await?;
        Ok(draft.id.clone())
    }

    pub async fn send_mail_draft(&self, id: &str) -> Result<()> {
        self.mail_request(
            Method::Post,
            &format!("{}/send", urls::mail_message(id)),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn attach_mail_file(&self, id: &str, name: &str, bytes: &[u8]) -> Result<()> {
        if bytes.len() >= 3 * 1024 * 1024 {
            return Err(Error::Upload("Large file requires a session".into()));
        }
        let data = json!({"@odata.type":"#microsoft.graph.fileAttachment","name":name,"contentBytes":STANDARD.encode(bytes)});
        self.mail_request(
            Method::Post,
            &format!("{}/attachments", urls::mail_message(id)),
            Some(data),
        )
        .await?;
        Ok(())
    }

    pub async fn mail_upload_url(&self, id: &str, name: &str, size: u64) -> Result<String> {
        let url = format!("{}/attachments/createUploadSession", urls::mail_message(id));
        let data = self
            .mail_request(
                Method::Post,
                &url,
                Some(json!({"AttachmentItem":{"attachmentType":"file","name":name,"size":size}})),
            )
            .await?;
        data["uploadUrl"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| unexpected_shape(&url))
    }

    pub async fn mail_files(&self, id: &str) -> Result<Vec<Attachment>> {
        let mut url = format!(
            "{}/attachments?$select=id,name,size,isInline",
            urls::mail_message(id)
        );
        let mut files = Vec::new();
        loop {
            let data = self.mail_get(&url).await?;
            for item in data["value"]
                .as_array()
                .ok_or_else(|| unexpected_shape(&url))?
            {
                if item["@odata.type"] != "#microsoft.graph.fileAttachment" {
                    continue;
                }
                if let Some(id) = item["id"].as_str() {
                    files.push(Attachment {
                        id: id.into(),
                        name: item["name"].as_str().unwrap_or("file").into(),
                        size: item["size"].as_u64().unwrap_or(0),
                        inline: item["isInline"] == true,
                    });
                }
            }
            let Some(next) = next_link(&data)? else { break };
            url = next;
        }
        Ok(files)
    }
}

pub fn file_url(id: &str, attachment: &str) -> String {
    format!(
        "{}/attachments/{}/$value",
        urls::mail_message(id),
        urls::segment(attachment)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mail_draft_escapes_input_and_keeps_quote_and_recipients() {
        let mut d = Draft {
            to: "a@example.test; b@example.test".into(),
            text: "a < b\n&".into(),
            original_html: "<p>quote</p>".into(),
            ..Default::default()
        };
        assert!(d.valid(true));
        assert_eq!(d.payload()["toRecipients"].as_array().unwrap().len(), 2);
        assert_eq!(
            d.payload()["body"]["content"],
            "<div>a &lt; b<br>&amp;</div><p>quote</p>"
        );
        d.to.clear();
        assert!(d.valid(false) && !d.valid(true));
        d.cc = "bad".into();
        assert!(!d.valid(true));
    }
    #[test]
    fn mail_next_links_stay_on_graph() {
        assert!(
            next_link(&json!({"@odata.nextLink":"https://graph.microsoft.com.evil.test/"}))
                .is_err()
        );
        assert_eq!(
            file_url("a/b", "c+d"),
            "https://graph.microsoft.com/v1.0/me/messages/a%2Fb/attachments/c%2Bd/$value"
        );
    }
}
