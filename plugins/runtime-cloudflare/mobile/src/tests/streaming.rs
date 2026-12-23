use super::Worker;
use nacho_contracts::{
    agent::{RunTurnReq, SteerReq},
    llm::{ImageAttachment, ModelConfig},
};
use serde_json::{Value, json};

const POST: &str = "POST /sessions/t/turn/stream";
const ATTACH: &str = "GET /sessions/t/turn/stream";

fn model() -> ModelConfig {
    serde_json::from_value(
        json!({"provider":"acp:ready","model":"fast","base_url":"","api_key":"do-not-forward"}),
    )
    .unwrap()
}

fn photo() -> ImageAttachment {
    ImageAttachment {
        id: "image-1".into(),
        name: "picture.png".into(),
        mime_type: "image/png".into(),
        size_bytes: 8,
        data_base64: "iVBORw0KGgo=".into(),
    }
}

fn done(id: &str, phase: Value) -> String {
    let frame = json!({"type":"done","turn":{
        "session_id":id,"turn_id":1,"phase":phase,"step":1,"steps_executed":1
    },"seq":42,"has_children":true});
    format!("data: {frame}\n\n")
}

fn completed() -> String {
    done("t", json!({"phase":"completed","answer":"Hello"}))
}

#[tokio::test]
async fn streaming_send_and_steer_carry_images_and_only_root_text() {
    let worker = Worker::new().await;
    let serve = async {
        let request = worker.request(POST).await;
        let turn: RunTurnReq = serde_json::from_value(request.body.clone()).unwrap();
        assert_eq!(turn.session_id, "t");
        assert_eq!(turn.model_config.provider, "acp:ready");
        assert!(request.body["model_config"].get("api_key").is_none());
        assert_eq!(turn.images, [photo()]);
        assert_eq!(turn.supports_vision, Some(true));
        let mut frames = String::from(": keepalive\n\ndata: {\"type\":\"event\",\"event\":{}}\n\n");
        frames += "data: {\"type\":\"delta\",\"session_id\":\"child\",\"delta\":\"ignored\"}\n\n";
        frames +=
            "data: {\"type\":\"delta\",\r\ndata: \"session_id\":\"t\",\"delta\":\"Hello\"}\r\n\r\n";
        frames += &completed();
        request.sse(&frames).await;
        let steer = worker
            .request("POST /sessions/t/service/service.loop/steer")
            .await;
        let body: SteerReq = serde_json::from_value(steer.body.clone()).unwrap();
        assert_eq!(body.images, [photo()]);
        assert!(body.visible);
        steer.json(json!({"queued":1})).await;
    };
    let use_client = async {
        let mut draft = String::new();
        worker
            .client
            .send("t", ("", vec![photo()]), &model(), |part| {
                draft.push_str(&part)
            })
            .await
            .unwrap();
        assert_eq!(draft, "Hello");
        worker
            .client
            .steer_with_images("t", "", vec![photo()])
            .await
            .unwrap();
    };
    tokio::join!(use_client, serve);
}

#[tokio::test]
async fn dropped_post_is_never_replayed_and_get_recovers_current_draft() {
    let worker = Worker::new().await;
    let serve = async {
        worker
            .request(POST)
            .await
            .sse("data: {\"type\":\"delta\",\"session_id\":\"t\",\"delta\":\"H\"}\n\n")
            .await;
        let mut frames = String::from(
            "data: {\"type\":\"snapshot\",\"drafts\":{\"t\":\"Hel\",\"other\":\"secret\"},\"seq\":2}\n\n",
        );
        frames += "data: {\"type\":\"delta\",\"session_id\":\"t\",\"delta\":\"lo\"}\n\n";
        frames += &completed();
        worker.request(ATTACH).await.sse(&frames).await;
        worker
            .request(ATTACH)
            .await
            .sse("data: {\"type\":\"idle\"}\n\n")
            .await;
    };
    let use_client = async {
        let mut draft = String::new();
        let result = worker
            .client
            .send("t", ("Hi", vec![]), &model(), |part| draft.push_str(&part))
            .await;
        assert!(result.is_err());
        assert_eq!(draft, "H");
        draft.clear();
        worker
            .client
            .stream("t", |part| draft.push_str(&part))
            .await
            .unwrap();
        assert_eq!(draft, "Hello");
        worker
            .client
            .stream("t", |_| panic!("unexpected delta"))
            .await
            .unwrap();
    };
    tokio::join!(use_client, serve);
}

#[tokio::test]
async fn rejects_invalid_frames_wrong_session_failed_turn_and_stream_errors() {
    let worker = Worker::new().await;
    for frame in [
        "data: not json\n\n".to_owned(),
        done("other", json!({"phase":"completed","answer":"wrong"})),
        done("t", json!({"phase":"failed","error":"secret"})),
        "data: {\"type\":\"error\",\"message\":\"secret\"}\n\n".to_owned(),
    ] {
        let serve = async { worker.request(ATTACH).await.sse(&frame).await };
        let (result, ()) = tokio::join!(worker.client.stream("t", |_| {}), serve);
        assert!(!result.unwrap_err().to_string().contains("secret"));
    }
}

#[tokio::test]
async fn pending_approval_is_valid_terminal_turn() {
    let worker = Worker::new().await;
    let frame = done(
        "t",
        json!({"phase":"pending_approval","call_id":"c","request_id":"r"}),
    );
    let serve = async { worker.request(ATTACH).await.sse(&frame).await };
    let (result, ()) = tokio::join!(worker.client.stream("t", |_| {}), serve);
    result.unwrap();
}

#[tokio::test]
async fn busy_turn_is_not_replayed() {
    let worker = Worker::new().await;
    let serve = async {
        worker
            .request(POST)
            .await
            .respond(
                "409 Conflict",
                "application/json",
                r#"{"error":"turn_busy"}"#,
            )
            .await;
    };
    let selection = model();
    let (result, ()) = tokio::join!(
        worker
            .client
            .send("t", ("hello", vec![]), &selection, |_| {}),
        serve
    );
    assert!(result.unwrap_err().to_string().contains("busy"));
}

#[test]
fn rejects_empty_messages_invalid_mimes_and_malformed_image_lengths() {
    assert!(crate::validate_message(" ", &[]).is_err());
    let mut image = photo();
    image.mime_type = "application/octet-stream".into();
    assert!(crate::validate_message("", &[image]).is_err());
    let mut image = photo();
    image.size_bytes = 1;
    assert!(crate::validate_message("caption", &[image]).is_err());
    assert!(crate::validate_message("", &vec![photo(); 11]).is_err());
}
