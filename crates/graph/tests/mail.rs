use graph::{
    Graph,
    mail_actions::{Action, Compose},
};
use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, OpenedTab, Result, Session, SessionConfig, TabChannel, Transport,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Mock {
    answers: Arc<Mutex<VecDeque<(u16, Value)>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Transport for Mock {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn wake(&self, _: App) -> BoxFuture<'_, Result<()>> {
        self.check()
    }
    fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async { Ok(Diagnosis::default()) })
    }
    fn open(&self, _: App, _: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        let answers = self.answers.clone();
        let requests = self.requests.clone();
        Box::pin(async move {
            let TabChannel {
                control,
                mut commands,
                ..
            } = TabChannel::new(false);
            tokio::spawn(async move {
                while let Some(mut cmd) = commands.recv().await {
                    if !cmd.begin_dispatch() {
                        continue;
                    }
                    if cmd.method != "Runtime.evaluate" {
                        cmd.respond(Ok(json!({})));
                        continue;
                    }
                    requests
                        .lock()
                        .unwrap()
                        .push(cmd.params["expression"].as_str().unwrap().into());
                    let (status, body) = answers
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("unexpected mail request");
                    cmd.respond(Ok(
                        json!({"result":{"value":{"results":[{"status":status,"body":body}]}}}),
                    ));
                }
            });
            Ok(Some((control, None)))
        })
    }
}
async fn graph(answers: Vec<(u16, Value)>) -> (Graph, Arc<Mock>) {
    let mock = Arc::new(Mock {
        answers: Arc::new(Mutex::new(answers.into())),
        requests: Arc::default(),
    });
    let home = Session::with_transport(
        mock.clone(),
        SessionConfig {
            apps: &[App::Teams],
            ..SessionConfig::default()
        },
    )
    .await
    .unwrap();
    let graph = Graph::new(home.in_tenant("guest")).with_home_drive(home);
    assert_eq!(graph.session().tenant(), Some("guest"));
    assert_eq!(graph.mail_session().unwrap().tenant(), None);
    (graph, mock)
}

#[tokio::test]
async fn mail_folders_page_children_and_open_by_id() {
    let (graph,mock)=graph(vec![
        (200,json!({"value":[{"id":"a","displayName":"Alerts","childFolderCount":2,"unreadItemCount":15}],"@odata.nextLink":"https://graph.microsoft.com/v1.0/me/mailFolders/inbox/childFolders?$skip=1"})),
        (200,json!({"value":[{"id":"b","displayName":"Alerts"}]})),
        (200,json!({"value":[]})),
    ]).await;
    let folders = graph.mail_folders(Some("inbox")).await.unwrap();
    assert_eq!(folders.len(), 2);
    assert!(folders[0].has_children);
    assert_eq!(folders[0].unread, 15);
    graph.mail_page(&folders[1].id, "", None).await.unwrap();
    let calls = mock.requests.lock().unwrap();
    assert!(calls[0].contains("inbox/childFolders"));
    assert!(calls[2].contains("mailFolders/b/messages"));
}

#[tokio::test]
async fn mail_reply_all_keeps_server_recipients_and_sends_only_on_request() {
    let (graph,mock)=graph(vec![
        (201,json!({"id":"draft","isDraft":true,"toRecipients":[{"emailAddress":{"name":"User","address":"a@example.test"}}],
            "ccRecipients":[{"emailAddress":{"address":"b@example.test"}}],"body":{"contentType":"html","content":"<p>original</p>"}})),
        (200,json!({"id":"draft"})),(201,json!({"id":"file"})),(202,Value::Null)
    ]).await;
    let mut draft = graph
        .prepare_mail("source", Compose::ReplyAll)
        .await
        .unwrap();
    assert_eq!(draft.to, "a@example.test");
    assert_eq!(draft.cc, "b@example.test");
    draft.text = "updated".into();
    assert_eq!(graph.save_mail(&draft).await.unwrap(), "draft");
    graph
        .attach_mail_file(&draft.id, "test.txt", b"demo")
        .await
        .unwrap();
    assert_eq!(mock.requests.lock().unwrap().len(), 3);
    graph.send_mail_draft(&draft.id).await.unwrap();
    let calls = mock.requests.lock().unwrap();
    for (req, part) in calls.iter().zip([
        "source/createReplyAll",
        "updated",
        "draft/attachments",
        "draft/send",
    ]) {
        assert!(req.contains(part));
    }
}

#[tokio::test]
async fn mail_cache_preserves_body_and_refuses_stale_permanent_delete() {
    let (graph,mock)=graph(vec![
        (200,json!({"value":[{"id":"m","parentFolderId":"trash","webLink":"https://outlook.office.com/","body":{"contentType":"html","content":"<p>offline</p>"}}]})),
        (200,json!({"id":"trash"})),(200,json!({"parentFolderId":"inbox"}))
    ]).await;
    let page = graph.mail_page("deleteditems", "", None).await.unwrap();
    let restored: graph::mail_actions::MailPage =
        serde_json::from_slice(&serde_json::to_vec(&page).unwrap()).unwrap();
    assert_eq!(restored.messages[0].body_html, "<p>offline</p>");
    assert!(
        graph
            .mail_action(&restored.rows[0], Action::Delete)
            .await
            .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 3);
}
