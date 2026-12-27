use super::{controls::*, *};
use crate::qr;
use nacho_mobile_client::Client;
pub(super) enum Pairing {
    Welcome,
    Alternatives,
    Scan(scanner::Scanner),
    Confirm { origin: String, code: String },
}

impl Bootstrap {
    pub(super) fn welcome(
        &self,
        pairing: &Pairing,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if let Pairing::Scan(scanner) = pairing {
            return scanner.render(window, cx);
        }
        let body = self.header(window);
        let body = match pairing {
            Pairing::Confirm { origin, .. } => body
                .child(note("Check that this address matches Nacho on your desktop. Pair only with a Cloud account you trust."))
                .child(col().bg(rgb(CARD)).rounded_lg().p_4().child(origin.clone()))
                .child(button("Pair device",true,cx,Self::pair))
                .child(button("Cancel",false,cx,Self::back)),
            Pairing::Alternatives if self.pairing_busy.is_none() => body
                .child(note("Copy your one-time pairing code or save the QR image to this phone."))
                .child(button("Paste pairing code", false, cx, |this, _, cx| {
                    if let Some(code) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        this.preview(code);
                    } else {
                        this.pairing_error = Some("Copy the pairing code first.".into());
                    }
                }))
                .child(button("Import QR image", false, cx, |this, _, cx| this.pick(cx)))
                .child(button("Back", false, cx, Self::back).bg(rgb(BG))),
            Pairing::Welcome if self.pairing_busy.is_none() => body
                .child(note("On your computer, open the account menu at the bottom left of Nacho. Choose Devices → Show QR code for pairing."))
                .child(col().gap_1()
                    .child(button("Scan QR code", true, cx, Self::scan)
                        .flex_row_reverse().gap_2().child(svg().path("icons/qr-code.svg").size(px(20.)).text_color(rgb(BG))))
                    .child(button("Other ways to pair", false, cx, |this, _, _| {
                        this.pairing_error = None;
                        this.launch = Launch::Unpaired(Pairing::Alternatives);
                    }).bg(rgb(BG)).text_color(rgb(MUTED)))),
            _ => body,
        };
        pane("welcome").items_center().px_2().child(body)
    }

    fn header(&self, window: &Window) -> Div {
        let compact = window.viewport_size().height < px(540.);
        let title = if matches!(self.launch, Launch::Unpaired(Pairing::Alternatives)) {
            "Other ways to pair"
        } else {
            "Pair this phone"
        };
        let header = col()
            .gap_1()
            .child(
                note("NACHO CLOUD")
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ACCENT)),
            )
            .child(
                div()
                    .text_size(px(if compact { 23. } else { 29. }))
                    .font_weight(FontWeight::BOLD)
                    .child(title),
            );
        col()
            .max_w(px(420.))
            .flex_none()
            .gap_5()
            .py_5()
            .when(compact, |c| c.gap_3().py_1())
            .child(
                col()
                    .gap_4()
                    .when(compact, |c| c.flex_row().items_center())
                    .child(
                        img(nacho_gpui::BRAND_LOGO.clone())
                            .size(px(if compact { 48. } else { 76. }))
                            .flex_none(),
                    )
                    .child(header),
            )
    }

    pub(super) fn sign_out(&self, origin: &str, cx: &mut Context<Self>) -> impl IntoElement {
        pane("logout").child(heading("Sign out of Nacho?").flex_none())
            .child(origin.to_owned())
            .child(note("Signing out removes this phone’s saved login, local threads and files. Cloud threads and running turns are not deleted. Revoke the device separately on desktop."))
            .child(button("Sign out",true,cx,Self::logout))
            .child(button("Cancel",false,cx,Self::back))
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        if self.pairing_busy.is_some() {
            return;
        }
        self.pairing_busy = Some("Reading image…");
        self.pairing_error = None;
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
                this.pairing_busy = None;
                match result {
                    Ok(Some(code)) => this.preview(code),
                    Ok(None) => {}
                    Err(e) => this.pairing_error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn preview(&mut self, code: String) {
        self.pairing_error = None;
        match Client::pairing_origin(code.trim()) {
            Ok(origin) => self.launch = Launch::Unpaired(Pairing::Confirm { origin, code }),
            Err(e) => self.pairing_error = Some(e.to_string()),
        }
    }

    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pairing_busy.is_some() || self.storage.is_none() {
            return;
        }
        let Launch::Unpaired(Pairing::Confirm { code, .. }) =
            std::mem::replace(&mut self.launch, Launch::Booting { setup: true })
        else {
            return;
        };

        self.pairing_error = None;
        let job = self
            .runtime
            .spawn(async move { Client::pair(code.trim()).await });
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.launch = Launch::Unpaired(Pairing::Welcome);
                match result {
                    Ok(Ok(credentials)) => this.mount(credentials, true, window, cx),
                    Ok(Err(e)) => this.pairing_error = Some(e.to_string()),
                    Err(_) => {
                        this.pairing_error =
                            Some("Pairing interrupted. Get a new code and try again.".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
