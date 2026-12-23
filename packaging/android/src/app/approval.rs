use super::{controls::*, *};
use nacho_contracts::decision::DecisionKind;

impl Shell {
    pub(super) fn review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = pane("review");
        for record in &self.room.feed.approvals {
            let req = &record.request;
            let DecisionKind::Approval { actions } = &req.kind else {
                continue;
            };
            let mut card = col()
                .id(SharedString::from(record.id.clone()))
                .flex_shrink_0()
                .p_3()
                .rounded_lg()
                .bg(rgb(CARD))
                .child(div().font_weight(FontWeight::BOLD).child(req.title.clone()))
                .child(req.summary.clone())
                .child(note(req.detail.clone()))
                .when_some(req.warning.clone(), |view, text| {
                    view.child(note(text).text_color(rgb(ACCENT)))
                });
            for fact in &req.review {
                card = card
                    .child(note(fact.label.clone()))
                    .child(fact.value.clone());
            }
            for (i, action) in actions.iter().enumerate() {
                let request = record.id.clone();
                let id = action.id.clone();
                card = card
                    .when_some(action.description.clone(), |view, desc| {
                        view.child(note(desc))
                    })
                    .child(
                        div()
                            .id(("approval", i))
                            .role(accesskit::Role::Button)
                            .aria_label(action.label.clone())
                            .rounded_lg()
                            .min_h(px(48.))
                            .bg(rgb(BG))
                            .p_3()
                            .text_color(rgb(if action.accepted { ACCENT } else { FG }))
                            .child(action.label.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resolve(request.clone(), id.clone(), cx)
                            })),
                    );
            }
            list = list.child(card);
        }
        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .child(button("Back", false, cx, Self::back))
                    .child(heading("Review request")),
            )
            .child(list)
    }
}
