use crate::host::block_on;
use crate::manifest::{REQUIRES, SERVICE};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub struct Device {
    kernel: Kernel,
    deps: Arc<Dependencies>,
}

struct Dependencies {
    runtimes: Option<Mutex<Value>>,
    registry: &'static str,
    descriptor: Mutex<Value>,
    registrations: Mutex<Vec<Value>>,
    requests: Mutex<Vec<Value>>,
    kv: Mutex<std::collections::BTreeMap<(String, String), Value>>,
    key: Option<&'static str>,
}

impl Device {
    pub fn mount(
        plugin: impl PluginInstance + 'static,
        registry: &'static str,
        default: Option<&str>,
        key: Option<&'static str>,
    ) -> Self {
        let kernel = Kernel::new();
        let deps = Arc::new(Dependencies {
            runtimes: default.map(|id| Mutex::new(json!({
                "default_runtime_id":id,
                "runtimes":[{"id":"local","readiness":"ready"},{"id":"remote","readiness":"ready"}]
            }))),
            registry,
            descriptor: Mutex::new(json!({"id":"boat","readiness":"ready","instance_spec":"Cloud VM","rate_card":{"vm_rate_multiplier":2.0}})),
            registrations: Mutex::default(),
            requests: Mutex::default(),
            kv: Mutex::default(),
            key,
        });
        block_on(kernel.register_plugin(deps.clone(), Payload::empty())).unwrap();
        block_on(kernel.register_plugin(Arc::new(plugin), Payload::empty())).unwrap();
        Self { kernel, deps }
    }

    pub fn registered(&self) -> Value {
        self.deps
            .registrations
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }

    pub fn requests(&self) -> Vec<Value> {
        self.deps.requests.lock().unwrap().clone()
    }

    pub fn invoke(&self, method: &str, input: Value) -> Value {
        let result = block_on(self.kernel.call_service(
            SERVICE,
            method,
            Payload::json(&input).unwrap(),
        ))
        .unwrap();
        result.parse_json().unwrap()
    }

    fn event(&self, value: Value) {
        let data = Payload::json(&value).unwrap();
        block_on(self.kernel.emit(topics::UI_UPDATED, data)).unwrap();
    }

    pub fn check_events(&self, missing: &str) {
        let runtimes = self.deps.runtimes.as_ref().unwrap();
        assert!(
            self.requests()
                .iter()
                .all(|request| request["require_enrollment"] == true)
        );
        runtimes.lock().unwrap()["runtimes"]
            .as_array_mut()
            .unwrap()
            .pop();
        self.event(json!({"kind":"runtimes"}));
        assert_eq!(self.registered()["readiness"], missing);
        let count = self.deps.registrations.lock().unwrap().len();
        for kind in ["acp_remote", "sandboxes", "runtime_cache", "runtime"] {
            self.event(json!({"kind":kind}));
        }
        assert_eq!(self.deps.registrations.lock().unwrap().len(), count);
        runtimes.lock().unwrap()["runtimes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"remote","readiness":"ready"}));
        self.event(json!({"kind":"runtimes"}));
        assert_eq!(self.registered()["readiness"], "ready");
        self.deps.descriptor.lock().unwrap()["readiness"] = json!(missing);
        self.event(json!({"kind":"runtime","pool_changed":true}));
        assert_eq!(self.registered()["readiness"], missing);
        self.deps.descriptor.lock().unwrap()["readiness"] = json!("ready");
        self.event(json!({"kind":"runtime","pool_changed":true}));
        assert_eq!(self.registered()["readiness"], "ready");
        self.deps.descriptor.lock().unwrap()["id"] = json!("unrelated");
        self.event(json!({"kind":"runtime","pool_changed":true}));
        assert_eq!(self.registered()["readiness"], missing);
        self.deps.descriptor.lock().unwrap()["id"] = json!("boat");
        self.deps.descriptor.lock().unwrap()["offline"] = json!(true);
        self.event(json!({"kind":"runtime","pool_changed":true}));
        assert_eq!(self.registered()["readiness"], missing);
        self.deps.descriptor.lock().unwrap()["offline"] = json!(false);
        runtimes.lock().unwrap()["default_runtime_id"] = json!("remote");
        self.event(json!({"kind":"runtimes"}));
        assert_eq!(self.registered()["readiness"], "ready");
        runtimes.lock().unwrap()["runtimes"][1]["enabled"] = json!(false);
        self.event(json!({"kind":"runtimes"}));
        assert_eq!(self.registered()["readiness"], missing);
    }
}

impl Dependencies {
    fn pool(&self, request: Value) -> Value {
        assert_eq!(request["runtime_id"], "remote");
        self.requests.lock().unwrap().push(request.clone());
        if request["method"] != "list" {
            assert_eq!(request["service"], SERVICE);
            return json!({"ok":true,"method":request["method"]});
        }
        assert_eq!(request["service"], self.registry);
        let desc = self.descriptor.lock().unwrap();
        let other = json!({"id":"other","readiness":"ready"});
        match self.registry {
            services::ACP_REMOTE => json!({"hosts":[other,*desc]}),
            services::SANDBOXES => json!({"providers":[{"provider":other},{"provider":*desc}]}),
            _ => panic!("unexpected registry"),
        }
    }
}

impl PluginInstance for Dependencies {
    fn describe(&self) -> Manifest {
        let mut provides = REQUIRES.map(str::to_owned).to_vec();
        if self.runtimes.is_some() {
            provides.push(services::RUNTIMES.to_owned());
        }
        Manifest {
            id: "test.dependencies".into(),
            version: "1".into(),
            provides,
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(&service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let input: Value = input.parse_json()?;
            let value = match (service, method) {
                (services::STORAGE, "kv_get") => {
                    let ns = input["namespace"].as_str().unwrap_or_default();
                    let k = input["key"].as_str().unwrap_or_default();
                    let value = if ns == "sandbox_boat" {
                        self.key.map(|key| json!({"api_key":key}))
                    } else if ns == "runtimes" && k == "default" {
                        self.runtimes
                            .as_ref()
                            .map(|list| list.lock().unwrap()["default_runtime_id"].clone())
                    } else {
                        self.kv
                            .lock()
                            .unwrap()
                            .get(&(ns.to_owned(), k.to_owned()))
                            .cloned()
                    };
                    json!({"value":value})
                }
                (services::STORAGE, "kv_put") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let k = input["key"].as_str().unwrap_or_default().to_owned();
                    self.kv.lock().unwrap().insert((ns, k), input["value"].clone());
                    Value::Null
                }
                (services::STORAGE, "kv_delete") => {
                    let ns = input["namespace"].as_str().unwrap_or_default().to_owned();
                    let k = input["key"].as_str().unwrap_or_default().to_owned();
                    self.kv.lock().unwrap().remove(&(ns, k));
                    Value::Null
                }
                (services::RUNTIMES, "list") => {
                    self.runtimes.as_ref().unwrap().lock().unwrap().clone()
                }
                (services::RUNTIMES, "pool_operation") => {
                    if self.descriptor.lock().unwrap()["offline"] == true {
                        return Err(KernelError::plugin("network", "offline"));
                    }
                    self.pool(input)
                }
                (services::ACP_REMOTE, "register_host") | (services::SANDBOXES, "register") => {
                    let row = input.get("host").unwrap_or(&input["provider"]);
                    self.registrations.lock().unwrap().push(row.clone());
                    Value::Null
                }
                _ => panic!("unexpected call {service}.{method}"),
            };
            Payload::json(&value)
        })
    }
}
