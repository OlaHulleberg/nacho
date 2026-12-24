use super::{controls::*, *};
use crate::qr;
use std::sync::LazyLock;

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../../assets/nacho-logo.png").to_vec(),
    ))
});

impl Bootstrap {
    pub(super) fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = pane("welcome")
            .px_2()
            .py_5()
            .gap_5()
            .child(img(LOGO.clone()).size(px(76.)).flex_shrink_0())
            .child(
                col()
                    .gap_1()
                    .child(
                        note("NACHO CLOUD")
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ACCENT)),
                    )
                    .child(
                        div()
                            .text_size(px(30.))
                            .font_weight(FontWeight::BOLD)
                            .child("Pair this phone"),
                    ),
            );
        if let Some((origin, _)) = &self.pairing {
            return body.child(note("Check that this address matches Nacho on your desktop. Pair only with a Cloud account you trust."))
                .child(col().bg(rgb(CARD)).rounded_lg().p_4().child(origin.clone()))
                .child(button("Pair device",true,cx,Self::pair))
                .child(button("Cancel",false,cx,Self::back));
        }
        body = body.child(note(
            "Use the Nacho pairing helper on your computer to generate a one-time code. Paste it here or import a saved QR image.",
        ));
        if self.busy.is_none() {
            body = body
                .child(button("Paste pairing code", true, cx, |this, _, cx| {
                    if let Some(code) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        this.preview(code);
                    } else {
                        this.error = Some("Copy the pairing code first.".into());
                    }
                }))
                .child(button("Import QR image", false, cx, |this, _, cx| {
                    this.pick(cx)
                }));
        }
        body.child(note(
            "Your threads and agents run in Nacho Cloud. No local workspace is required.",
        ))
    }

    pub(super) fn sign_out(&self, origin: &str, cx: &mut Context<Self>) -> impl IntoElement {
        pane("logout").child(heading("Sign out of Nacho?").flex_none())
            .child(origin.to_owned())
            .child(note("Signing out removes this phone’s saved login. Cloud threads and running turns are not deleted. Revoke the device separately on desktop."))
            .child(button("Sign out",true,cx,Self::logout))
            .child(button("Cancel",false,cx,Self::back))
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Reading image…");
        self.error = None;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |view, cx| {
            let result = match chosen.await {
                Ok(Ok(Some(paths))) => {
                    cx.background_executor()
                        .spawn(
                            async move { paths.first().map(|path| qr::import(path)).transpose() },
                        )
                        .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err("Could not open the Android file picker."),
            };
            let _ = view.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(Some(code)) => this.preview(code),
                    Ok(None) => {}
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview(&mut self, code: String) {
        self.error = None;
        match Client::pairing_origin(code.trim()) {
            Ok(origin) => self.pairing = Some((origin, code)),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.storage.is_none() {
            return;
        }
        let Some((_, code)) = self.pairing.take() else {
            return;
        };
        self.busy = Some("Connecting…");
        self.error = None;
        let job = self
            .runtime
            .spawn(async move { Client::pair(code.trim()).await });
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(Ok(credentials)) => this.mount(credentials, true, window, cx),
                    Ok(Err(e)) => this.error = Some(e.to_string()),
                    Err(_) => {
                        this.error =
                            Some("Pairing interrupted. Get a new code and try again.".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
