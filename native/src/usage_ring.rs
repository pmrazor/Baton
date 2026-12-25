//! The context ring under the message box and its card: what this conversation and its account used
//! (`UsagePanel.tsx` of the React app).

use baton_model::{QuotaEntry, QuotaStatus, Session, SessionUsage, TurnStats, account_key, profile_of};
use gpui::{prelude::*, *};
use gpui_component::popover::Popover;

use crate::{
    chat_banners::{fmt_reset_remaining, now_ms},
    composer_menu::{popover, section},
    pickers::account_label,
    shell_menu::{Trigger, tip},
    store::Store,
    theme::{Tokens, text, tokens},
};

/// Past this share of the context window, warn that compaction is near.
const CONTEXT_WARN: f32 = 0.8;

/// Mirrors `fmtTokens` in `UsagePanel.tsx`.
pub(crate) fn fmt_tokens(n: u64) -> String {
    match n {
        1_000_000.. if n.is_multiple_of(1_000_000) => format!("{}M", n / 1_000_000),
        1_000_000.. => format!("{:.1}M", n as f64 / 1_000_000.0),
        1000.. => format!("{:.1}K", n as f64 / 1000.0),
        _ => n.to_string(),
    }
}

/// How full the context is, 0 to 1.
fn ratio(usage: Option<&SessionUsage>) -> f32 {
    usage.filter(|u| u.size > 0).map_or(0., |u| (u.used as f32 / u.size as f32).min(1.))
}

fn turn_text(turn: &TurnStats) -> String {
    let mut text = format!("{:.1}s", turn.duration_ms as f64 / 1000.);
    if let Some(output) = turn.output_tokens {
        let input = fmt_tokens(turn.input_tokens.unwrap_or(0));
        text += &format!(" · 입력 {input} · 출력 {}", fmt_tokens(output));
    }
    text
}

fn quota_text(entry: &QuotaEntry, now: u64) -> String {
    let used = entry.utilization.map(|percent| format!("{}% 사용", percent.round()));
    let reset = entry.resets_at.map(|at| fmt_reset_remaining(at, now));
    [used, reset, entry.detail.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// What the card shows, taken out of the store when the row under the message box is drawn.
struct Usage {
    context: Option<SessionUsage>,
    turn: Option<TurnStats>,
    /// The agent knows `/compact`.
    compact: bool,
    account: String,
    identity: Option<String>,
    /// `None` until the account's usage was reported once.
    entries: Option<Vec<QuotaEntry>>,
}

impl Usage {
    fn read(store: &Store, session: &Session) -> Self {
        let state = &store.state;
        let account = account_key(&session.agent_id, profile_of(&session.launch));
        let identity = state.identities.get(&account).and_then(|status| {
            let email = status.account.as_ref()?.email.clone()?;
            Some(match &status.label {
                Some(label) => format!("{email} · {label}"),
                None => email,
            })
        });
        Self {
            context: session.usage.clone().filter(|u| u.size > 0),
            turn: session.last_turn.clone(),
            compact: session.commands.iter().flatten().any(|command| command.name == "compact"),
            account: account_label(state, session),
            identity,
            entries: state.account_usage.get(&account).map(|usage| usage.entries.values().cloned().collect()),
        }
    }

    fn card(&self, cx: &App) -> Vec<AnyElement> {
        let t = tokens(cx);
        let body = |first: bool| section(first, "", cx).when(!first, |d| d.mt(px(8.)).pt(px(8.)));
        let small = |text: String| div().text_size(crate::theme::text(12.)).text_color(t.muted).child(text);
        let head = |text: String| {
            div().mb(px(6.)).text_size(crate::theme::text(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_2).child(text)
        };
        let row = |label: &'static str, value: AnyElement| {
            let label = div().text_color(t.muted).child(label);
            let row = div().flex().items_center().justify_between().gap(px(10.)).py(px(3.)).text_size(text(12.5));
            row.child(label).child(div().flex().items_center().gap(px(8.)).child(value))
        };

        let full = ratio(self.context.as_ref());
        let context = match &self.context {
            Some(u) => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(bar(full * 100., t).w(px(80.)))
                .child(format!("{} / {}", fmt_tokens(u.used), fmt_tokens(u.size))),
            None => div().text_color(t.muted).child("—"),
        };
        let warning = (full >= CONTEXT_WARN).then(|| {
            let percent = (full * 100.).round();
            let mut text = format!("컨텍스트가 {percent}% 찼어요. 더 차면 에이전트가 앞부분을 자동으로 요약해요.");
            if self.compact {
                text += " 지금 정리하려면 입력창에 /compact를 보내세요.";
            }
            div()
                .mt(px(2.))
                .mb(px(8.))
                .px(px(10.))
                .py(px(8.))
                .border_1()
                .border_color(t.warn)
                .rounded(px(8.))
                .bg(Rgba { a: 0.12, ..t.warn })
                .text_size(crate::theme::text(12.5))
                .line_height(relative(1.5))
                .child(text)
        });
        let cost = self.context.as_ref().and_then(|u| u.cost.as_ref()).map(|cost| {
            let unit = if cost.currency == "USD" { "$".to_owned() } else { format!("{} ", cost.currency) };
            let value = div()
                .id("usage-cost")
                .tooltip(tip("에이전트가 API 단가로 환산한 값이에요. 구독 요금과는 달라요."))
                .child(format!("≈ {unit}{:.2}", cost.amount));
            row("예상 비용", value.into_any_element())
        });
        let chat = body(true)
            .child(head("이 대화".into()))
            .child(row("컨텍스트", context.into_any_element()))
            .children(warning)
            .children(self.turn.as_ref().map(|turn| row("마지막 응답", turn_text(turn).into_any_element())))
            .children(cost);

        let none = match &self.entries {
            None => Some("아직 받은 계정 사용량이 없어요. 이 에이전트가 지원하면 응답 후에 표시돼요."),
            Some(entries) if entries.is_empty() => Some("표시할 한도 정보가 없어요."),
            Some(_) => None,
        };
        let now = now_ms();
        let quotas = self.entries.iter().flatten().map(|entry| {
            let (label, color) = match entry.status {
                QuotaStatus::Ok => ("정상", t.ok),
                QuotaStatus::Warning => ("주의", t.warn),
                QuotaStatus::Limited => ("한도 도달", t.danger),
            };
            let line = div().flex().justify_between().child(entry.label.clone());
            div()
                .py(px(4.))
                .text_size(text(12.5))
                .child(line.child(div().text_color(color).child(label)))
                .children(entry.utilization.map(|percent| bar(percent as f32, t).w_full().mt(px(5.)).mb(px(3.))))
                .child(small(quota_text(entry, now)))
        });
        let account = body(false)
            .child(head(format!("{} 계정", self.account)))
            .children(self.identity.clone().map(|identity| small(identity).mt(px(-2.)).mb(px(6.))))
            .children(none.map(|text| small(text.into())))
            .children(quotas);
        vec![div().w(px(300.)).px(px(6.)).py(px(4.)).child(chat).child(account).into_any_element()]
    }
}

fn bar(percent: f32, t: Tokens) -> Div {
    let percent = percent.clamp(0., 100.);
    let color = if percent > 80. { t.warn } else { t.accent };
    let fill = div().h_full().w(relative(percent / 100.)).rounded(px(3.)).bg(color);
    div().h(px(5.)).flex_none().rounded(px(3.)).overflow_hidden().bg(t.surface_3).child(fill)
}

pub fn usage_ring(store: &Store, session: &Session, cx: &App) -> Popover {
    let t = tokens(cx);
    let usage = Usage::read(store, session);
    let full = ratio(usage.context.as_ref());
    let alert = usage.entries.iter().flatten().any(|entry| entry.status != QuotaStatus::Ok);
    let color = if full > CONTEXT_WARN || alert { t.warn } else { t.accent };
    let mut trigger = Trigger::new("composer-usage").relative().size(px(28.)).justify_center().rounded(px(8.)).named("사용량");
    trigger.hovered = Some((t.hover.into(), t.text.into()));
    let dot = div().absolute().top(px(3.)).right(px(3.)).size(px(6.)).rounded(px(3.)).bg(t.warn);
    let trigger = trigger.child(ring(full, t.surface_3, color)).when(alert, |d| d.child(dot));
    popover("composer-usage-card", true, trigger, move |_, cx| usage.card(cx))
}

fn ring(ratio: f32, track: Rgba, fill: Rgba) -> impl IntoElement {
    const RADIUS: f32 = 7.;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = bounds.center();
            let length = std::f32::consts::TAU * RADIUS;
            // A sliver stays visible, so a nearly empty ring still reads as in use; an empty one shows its start.
            let end = if ratio > 0. { ratio.max(1.5 / length) } else { 0.001 };
            for (share, color) in [(1., track), (end, fill)] {
                let options = StrokeOptions { line_width: 2.2, line_cap: LineCap::Round, ..Default::default() };
                let mut path = PathBuilder::stroke(px(2.2)).with_style(PathStyle::Stroke(options));
                let at = |share: f32| {
                    let angle = std::f32::consts::TAU * share;
                    center + point(px(RADIUS * angle.sin()), px(-RADIUS * angle.cos()))
                };
                path.move_to(at(0.));
                // An arc can't span the whole circle, so it is drawn in two halves.
                for share in [share / 2., share] {
                    path.arc_to(point(px(RADIUS), px(RADIUS)), px(0.), false, true, at(share));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .size(px(18.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn numbers_read_as_in_the_react_app() {
        let tokens = [420, 1500, 2_000_000, 1_250_000].map(fmt_tokens);
        assert_eq!(tokens, ["420", "1.5K", "2M", "1.2M"]);
        let usage = |used, size| SessionUsage { used, size, cost: None };
        assert_eq!([usage(5, 0), usage(1, 4), usage(9, 4)].map(|u| ratio(Some(&u))), [0., 0.25, 1.]);

        let turn: TurnStats = serde_json::from_str(r#"{ "durationMs": 2440 }"#).unwrap();
        assert_eq!(turn_text(&turn), "2.4s");
        let turn = TurnStats { input_tokens: Some(1200), output_tokens: Some(300), ..turn };
        assert_eq!(turn_text(&turn), "2.4s · 입력 1.2K · 출력 300");

        let entry = QuotaEntry {
            id: "5h".into(),
            label: "5시간".into(),
            status: QuotaStatus::Ok,
            utilization: Some(41.6),
            resets_at: Some(1000 + 2 * 3_600_000),
            detail: Some("Max".into()),
        };
        assert_eq!(quota_text(&entry, 1000), "42% 사용 · 2시간 뒤 초기화 · Max");
    }
}
