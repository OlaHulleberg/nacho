use nacho_contracts::ui::{Forms, LOCAL_FORM, LocalForm, UiNode};

use super::*;

struct FormClient {
    forms: Forms,
    spec: LocalForm,
    children: Vec<UiNode>,
}

impl FormClient {
    async fn load(kernel: &Kernel) -> Result<Self, Box<dyn Error>> {
        let surface: Value = call_json(
            kernel,
            services::DECISIONS,
            "render_ui",
            &json!({"slot": "composer_top"}),
        )
        .await?;
        let card = &surface["root"]["children"][0]["children"][0];
        assert_eq!(card["style"]["exit"]["on"][0]["action_id"], "resolve");
        Ok(Self {
            forms: Forms::default(),
            spec: serde_json::from_value(card["style"]["local_form"].clone())?,
            children: serde_json::from_value(card["children"].clone())?,
        })
    }

    fn render(&mut self) -> Value {
        let view = self.forms.render(&self.spec, &self.children).unwrap();
        self.forms.end_frame();
        json!(&*view)
    }

    fn request(&mut self, id: &str) -> UiActionReq {
        let view = self.render();
        let node = find(&view, id).expect("rendered control");
        assert_eq!(node["service"], LOCAL_FORM);
        UiActionReq {
            surface_id: id.to_owned(),
            plugin_id: node["plugin_id"].as_str().unwrap().to_owned(),
            service: LOCAL_FORM.to_owned(),
            action_id: node["action_id"]
                .as_str()
                .or_else(|| node["submit_action"].as_str())
                .unwrap()
                .to_owned(),
            payload: node["payload"].clone(),
        }
    }

    fn click(&mut self, id: &str) {
        let req = self.request(id);
        assert!(self.forms.handle(&req).unwrap().is_none());
    }
}

fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id || node["field_id"] == id {
        return Some(node);
    }
    node.as_array()
        .or_else(|| node["children"].as_array())?
        .iter()
        .find_map(|n| find(n, id))
}

#[tokio::test(flavor = "multi_thread")]
async fn all_pages_are_local_and_one_validated_submission_resumes_the_loop()
-> Result<(), Box<dyn Error>> {
    let kernel = setup_kernel().await?;
    let id = ask_user(&kernel).await?.pending.unwrap().request_id;
    save_pending_checkpoint(&kernel, &id).await?;
    kernel.drain_events().await;
    let mut client = FormClient::load(&kernel).await?;
    let next = client.spec.next_id.clone();
    let linux = format!("decision-option-{id}-scope-linux");
    assert_eq!(find(&client.render(), &next).unwrap()["disabled"], true);
    client.click(&linux);
    assert_eq!(find(&client.render(), &linux).unwrap()["active"], true);
    assert_eq!(find(&client.render(), &next).unwrap()["disabled"], false);
    client.click(&next);
    let option = |name: &str| format!("decision-option-{id}-targets-{name}");
    let stale = client.request(&option("deb"));
    client.click(&option("appimage"));
    client.click(&option("dmg"));
    assert!(client.forms.handle(&stale)?.is_none());
    let view = client.render();
    assert!(find(&view, &option("deb")).is_none());
    assert!(view.to_string().contains("2 selected"));
    client.click(&format!("decision-back-{id}"));
    assert_eq!(find(&client.render(), &linux).unwrap()["active"], true);
    client.click(&next);
    client.click(&next);
    let mut enter = client.request(&format!("decision-{id}-notes"));
    enter.payload = json!({"text":"  "});
    assert!(client.forms.handle(&enter).is_err());
    enter.payload = json!({"text":" Friendly and short "});
    let submit = client.forms.handle(&enter)?.expect("submit");
    assert!(client.forms.handle(&enter)?.is_none());
    assert_eq!(submit.surface_id, next);
    assert_eq!(submit.action_id, "resolve");
    assert_eq!(
        submit.payload["answers"],
        json!([
            {"step_id":"scope","selected":["linux"]},
            {"step_id":"targets","selected":["dmg","appimage"]},
            {"step_id":"notes","text":"Friendly and short"}
        ])
    );
    let response = ui_dispatch(&kernel, submit).await?;
    assert!(response.ok, "{response:?}");
    verify_resolved(&kernel).await
}
