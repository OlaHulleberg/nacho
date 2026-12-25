use crate::{Client, Url, http};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

mod reads;
mod ui;

pub(crate) fn token() -> String {
    format!("ndev_{}", "ab".repeat(32))
}

pub(crate) struct Worker {
    listener: TcpListener,
    pub client: Client,
}

pub(crate) struct Request {
    socket: TcpStream,
    pub path: String,
    pub body: Value,
}

impl Worker {
    pub async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client {
            origin: Url::parse(&format!("http://{address}")).unwrap(),
            http: http::transport(Some(&token())).unwrap(),
            cooldown: http::Cooldown::default(),
        };
        Self { listener, client }
    }

    pub async fn request(&self, expected: &str) -> Request {
        let request = self.next().await;
        assert_eq!(request.path, expected);
        request
    }

    async fn next(&self) -> Request {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (socket, _) = self.listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut first = String::new();
            reader.read_line(&mut first).await.unwrap();
            let path = first.strip_suffix(" HTTP/1.1\r\n").unwrap().to_owned();
            let headers = read_headers(&mut reader).await;
            if path == "POST /sync/enroll" {
                assert!(!headers.contains_key("authorization"));
            } else {
                assert_eq!(headers["authorization"], format!("Bearer {}", token()));
            }
            if path.contains(" /ui/device") {
                assert!(headers["accept-encoding"].contains("gzip"));
                let header = &headers["x-nacho-ui-client"];
                assert!(header.len() <= 512);
                assert_eq!(
                    serde_json::from_str::<Value>(header).unwrap(),
                    serde_json::json!(ui::context())
                );
            } else {
                assert!(!headers.contains_key("x-nacho-ui-client"));
            }
            let body = if path.starts_with("POST ") {
                assert_eq!(headers["content-type"], "application/json");
                let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
                reader.read_exact(&mut bytes).await.unwrap();
                serde_json::from_slice(&bytes).unwrap()
            } else {
                Value::Null
            };
            Request {
                socket: reader.into_inner(),
                path,
                body,
            }
        })
        .await
        .unwrap()
    }
}

async fn read_headers(reader: &mut BufReader<TcpStream>) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            return headers;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
}

impl Request {
    pub async fn json(self, value: Value) {
        self.respond("200 OK", "application/json", &value.to_string())
            .await;
    }

    pub async fn respond(self, status: &str, mime: &str, body: &str) {
        self.bytes(status, &format!("Content-Type: {mime}"), body.as_bytes())
            .await;
    }

    async fn bytes(mut self, status: &str, headers: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status}\r\n{headers}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        self.socket.write_all(head.as_bytes()).await.unwrap();
        self.socket.write_all(body).await.unwrap();
    }
}
