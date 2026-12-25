use std::collections::{HashMap, HashSet};
use std::time::Duration;

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpProxyTurnReq};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::state::ProxyState;

#[derive(Clone)]
struct Client {
    http: reqwest::Client,
    binding: AcpMcpBinding,
}

type Encode = Box<dyn FnOnce(&Value) -> Value + Send>;

struct Pending {
    nonce: String,
    cancel: Option<oneshot::Sender<()>>,
    encode: Encode,
}

struct Delivery {
    key: String,
    nonce: String,
    reply: Option<Value>,
}

pub struct Decisions {
    client: Option<Client>,
    pending: HashMap<String, Pending>,
    closing: HashSet<String>,
    tx: mpsc::UnboundedSender<Delivery>,
    rx: mpsc::UnboundedReceiver<Delivery>,
}

impl Decisions {
    pub fn new(state: &ProxyState, req: &AcpProxyTurnReq) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let client = req
            .mcp
            .as_ref()
            .filter(|_| !req.ephemeral)
            .map(|binding| Client {
                http: state.http_client.clone(),
                binding: binding.clone(),
            });
        Self {
            client,
            pending: HashMap::new(),
            closing: HashSet::new(),
            tx,
            rx,
        }
    }

    pub fn available(&self) -> bool {
        self.client.is_some()
    }

    pub fn ask(
        &mut self,
        id: &Value,
        dialog: Value,
        encode: impl FnOnce(&Value) -> Value + Send + 'static,
    ) -> bool {
        let Some(client) = self.client.clone() else {
            return false;
        };
        let key = id.to_string();
        if self.pending.contains_key(&key) {
            return true;
        }
        let Ok(nonce) = crate::steering::uuid() else {
            return false;
        };
        let tx = self.tx.clone();
        let (cancel, rx) = oneshot::channel();
        self.pending.insert(
            key.clone(),
            Pending {
                nonce: nonce.clone(),
                cancel: Some(cancel),
                encode: Box::new(encode),
            },
        );
        tokio::spawn(async move {
            let reply = client.run(&nonce, dialog, rx).await;
            let _ = tx.send(Delivery { key, nonce, reply });
        });
        true
    }

    pub fn cancel(&mut self, id: &Value, answer: bool) {
        let key = id.to_string();
        let Some(pending) = self.pending.get_mut(&key) else {
            return;
        };
        if let Some(cancel) = pending.cancel.take() {
            let _ = cancel.send(());
        }
        if answer {
            let _ = self.tx.send(Delivery {
                key,
                nonce: pending.nonce.clone(),
                reply: None,
            });
        } else {
            self.pending.remove(&key);
        }
    }

    pub async fn next(&mut self) -> Option<Value> {
        while let Some(delivery) = self.rx.recv().await {
            if !self
                .pending
                .get(&delivery.key)
                .is_some_and(|p| p.nonce == delivery.nonce)
            {
                continue;
            }
            let pending = self.pending.remove(&delivery.key)?;
            let answer = delivery
                .reply
                .filter(|_| pending.cancel.is_some())
                .unwrap_or_default();
            return Some((pending.encode)(&answer));
        }
        None
    }

    fn withdraw(&mut self) -> impl Iterator<Item = Encode> + '_ {
        let closing = &mut self.closing;
        self.pending.drain().map(move |(_, p)| {
            if let Some(cancel) = p.cancel {
                closing.insert(p.nonce);
                let _ = cancel.send(());
            }
            p.encode
        })
    }

    pub fn cancel_replies(&mut self) -> Vec<Value> {
        self.withdraw().map(|encode| encode(&Value::Null)).collect()
    }

    pub async fn close(&mut self) {
        self.withdraw().for_each(drop);
        let ids = &mut self.closing;
        if ids.is_empty() {
            return;
        }
        let drain = async {
            while let Some(d) = self.rx.recv().await {
                ids.remove(&d.nonce);
                if ids.is_empty() {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
    }
}

impl Client {
    async fn run(
        &self,
        id: &str,
        dialog: Value,
        mut cancel: oneshot::Receiver<()>,
    ) -> Option<Value> {
        let create = json!({"action":"create","request_id":id,"dialog":dialog});
        let mut value = self.call(create).await.unwrap_or_default();
        while matches!(value["status"].as_str(), Some("pending" | "dispatching")) {
            let poll = async {
                tokio::time::sleep(Duration::from_millis(650)).await;
                self.call(json!({"action":"status","request_id":id})).await
            };
            tokio::select! {
                biased;
                _=&mut cancel => {
                    self.dismiss(id).await;
                    return None;
                }
                result=poll => {
                    let Some(v)=result else {
                        self.dismiss(id).await;
                        return Some(Value::Null);
                    };
                    value=v;
                }
            }
        }
        Some(value)
    }

    async fn dismiss(&self, id: &str) {
        let _ = self.call(json!({"action":"cancel","request_id":id})).await;
    }

    async fn call(&self, params: Value) -> Option<Value> {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"nacho/decision","params":params});
        let response = self
            .http
            .post(&self.binding.url)
            .bearer_auth(&self.binding.token)
            .header("content-type", "application/json")
            .body(request.to_string())
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut body: Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
        body.get_mut("result").map(Value::take)
    }
}
