use super::{controls::*, *};
use crate::media::{self, Import};
use std::sync::{Arc, LazyLock};

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../../assets/nacho-logo.png").to_vec(),
    ))
});

impl Shell {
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
                .child(button("Pair device",true,cx,|this,_,cx|this.pair(cx)))
                .child(button("Cancel",false,cx,Self::back));
        }
        body=body.child(note("Generate a single-use pairing code in Nacho on your desktop. Paste the code here or choose a saved image of the QR code."));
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
                    this.pick(true, cx)
                }));
        }
        body.child(note(
            "Your threads and agents run in Nacho Cloud. No local workspace is required.",
        ))
    }

    pub(super) fn sign_out(&self, cx: &mut Context<Self>) -> impl IntoElement {
        pane("logout").child(heading("Sign out of Nacho?").flex_none())
            .child(self.account.origin.clone())
            .child(note("Signing out removes this phone’s saved login. Cloud threads and running turns are not deleted. Revoke the device separately on desktop."))
            .child(button("Sign out",true,cx,|this,_,cx|this.logout(cx)))
            .child(button("Cancel",false,cx,Self::back))
    }

    pub(super) fn pick(&mut self, pairing: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Reading image…");
        self.error = None;
        let epoch = self.epoch;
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
                        .spawn(async move {
                            paths
                                .first()
                                .map(|path| media::import(path, pairing))
                                .transpose()
                        })
                        .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err("Could not open the Android file picker."),
            };
            let _ = view.update(cx, |this, cx| {
                if this.epoch != epoch {
                    return;
                }
                this.busy = None;
                match result {
                    Ok(Some(Import::Photo(photo))) => this.room.photo = Some(photo),
                    Ok(Some(Import::Code(code))) => this.preview(code),
                    Ok(None) => {}
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
