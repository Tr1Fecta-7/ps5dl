//! Drawing the window: title bar with the connection pill, the current
//! download, the add composer, the queue, and the settings and log sheets.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{
    button::{Button, ButtonRounded, ButtonVariants},
    h_flex,
    input::Input,
    popover::Popover,
    scroll::ScrollableElement,
    sheet::Sheet,
    slider::Slider,
    switch::Switch,
    v_flex, ActiveTheme, Disableable, Icon, IconName, Sizable, TitleBar, WindowExt,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use ps5dl_core::{human_bytes, human_eta, Job, JobState, Status};

use super::{Conn, Ps5dlApp, Runner};
use crate::assets::{WORDMARK_DL_PATH, WORDMARK_PS5_PATH};
use crate::theme::{palette, tabular, Palette, MONO, SANS};

// ------------------------------------------------------------- pieces --

const EXPIRED_TEXT: &str =
    "The link expired. Progress is kept. Paste a fresh link for the same file to get full speed back.";

/// Byte range of `part` inside `text`, for highlighting.
fn span(text: &str, part: &str) -> std::ops::Range<usize> {
    let start = text.find(part).unwrap_or(0);
    start..start + part.len()
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

fn shadow(color: Hsla, y: f32, blur: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The two-tone "ps5dl" wordmark.
fn wordmark(height: f32, p: &Palette) -> impl IntoElement {
    let width = height * 3.12;
    let half = |path: &'static str, color: Hsla| {
        svg()
            .path(path)
            .absolute()
            .top_0()
            .left_0()
            .w(px(width))
            .h(px(height))
            .text_color(color)
    };
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .child(half(WORDMARK_PS5_PATH, p.text1))
        .child(half(WORDMARK_DL_PATH, p.brand))
}

/// A glowing line that fades out at both ends.
fn glow_line(edge: Hsla, mid: Hsla, glow: Hsla) -> Div {
    let clear = with_alpha(edge, 0.);
    h_flex()
        .h(px(3.))
        .child(
            div()
                .flex_1()
                .h_full()
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(clear, 0.),
                    linear_color_stop(mid, 1.),
                ))
                .shadow(vec![shadow(glow, 2., 14.)]),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(mid, 0.),
                    linear_color_stop(clear, 1.),
                ))
                .shadow(vec![shadow(glow, 2., 14.)]),
        )
}

/// The light bar across the top of a card.
fn light_bar(edge: Hsla, mid: Hsla, glow: Hsla) -> Div {
    glow_line(edge, mid, glow)
        .absolute()
        .top_0()
        .left_0()
        .right_0()
}

fn card(p: &Palette) -> Div {
    v_flex()
        .bg(p.card)
        .border_1()
        .border_color(p.border)
        .rounded(px(14.))
        .shadow(vec![shadow(p.shadow, 4., 12.)])
}

fn chip(label: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    h_flex()
        .flex_none()
        .h(px(22.))
        .px(px(9.))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .child(label.into())
}

fn badge(icon: impl Into<Icon>, fg: Hsla, bg: Hsla, size: f32) -> Div {
    h_flex()
        .flex_none()
        .size(px(size))
        .rounded(px(size * 0.28))
        .bg(bg)
        .justify_center()
        .text_color(fg)
        .child(icon.into().size(px(size * 0.5)))
}

fn section(title: &'static str) -> Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

fn hint(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .text_size(px(11.5))
        .text_color(p.text3)
        .child(text.into())
}

fn plural(n: impl Into<u64>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "16.7 GB" → ("16.7", "GB").
fn split_unit(s: &str) -> (String, String) {
    match s.rsplit_once(' ') {
        Some((n, u)) => (n.to_string(), u.to_string()),
        None => (s.to_string(), String::new()),
    }
}

fn stat(title: &'static str, big: String, small: String, first: bool, p: &Palette) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(3.))
        .when(!first, |d| {
            d.pl(px(14.)).border_l_1().border_color(p.border)
        })
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text3)
                .child(title),
        )
        .child(
            h_flex()
                .items_baseline()
                .gap(px(4.))
                .font_features(tabular())
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(big),
                )
                .when(!small.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text3)
                            .child(small),
                    )
                }),
        )
}

/// A labelled row inside an input, like "Folder  /data/homebrew".
fn input_label(text: &'static str, p: &Palette) -> Div {
    div()
        .pr(px(4.))
        .font_family(SANS)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text3)
        .child(text)
}

// --------------------------------------------------------------- view --

impl Render for Ps5dlApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let online = self.conn == Conn::Online;
        let content = if online {
            v_flex()
                .gap_3()
                .child(self.render_hero(&p, cx))
                .child(self.render_add(&p, cx))
                .child(self.render_queue(&p, cx))
                .into_any_element()
        } else {
            self.render_welcome(&p, cx)
        };
        v_flex()
            .size_full()
            .bg(p.canvas)
            .text_color(p.text1)
            .font_family(SANS)
            .text_size(px(13.5))
            .child(self.render_title_bar(&p, window, cx))
            .child(
                div()
                    .id("body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .min_h_full()
                            .px_5()
                            .py_4()
                            .when(!online, |d| d.justify_center())
                            .child(content),
                    ),
            )
            .child(self.render_footer(&p, cx))
    }
}

impl Ps5dlApp {
    fn render_title_bar(
        &mut self,
        p: &Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let online = self.conn == Conn::Online;
        TitleBar::new().child(
            h_flex()
                .flex_1()
                .pr_2()
                .gap_1()
                .justify_between()
                .child(wordmark(17., p))
                .child(
                    h_flex()
                        .gap_1()
                        .child(self.render_pill(p, cx))
                        .when(online, |d| {
                            d.child(
                                Button::new("open-log")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(Lucide::TextAlignStart))
                                    .tooltip("PS5 log")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.open_log(window, cx)
                                        }),
                                    ),
                            )
                        })
                        .child(
                            Button::new("open-settings")
                                .ghost()
                                .small()
                                .icon(Icon::new(IconName::Settings))
                                .tooltip("Settings")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings(window, cx)
                                })),
                        ),
                ),
        )
    }

    fn render_pill(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (dot, ring, text): (Hsla, Hsla, SharedString) = match &self.conn {
            Conn::Online => (
                rgb(0x22C55E).into(),
                with_alpha(rgb(0x22C55E).into(), 0.18),
                self.target
                    .as_ref()
                    .map(|t| t.host.clone())
                    .unwrap_or_default()
                    .into(),
            ),
            Conn::Connecting => (p.brand, with_alpha(p.brand, 0.18), "Connecting…".into()),
            Conn::Offline(_) => (p.bad, with_alpha(p.bad, 0.18), "Can't reach the PS5".into()),
            Conn::Idle => (p.text3, with_alpha(p.text3, 0.), "Not connected".into()),
        };
        let pill_body = |chevron: bool| {
            h_flex()
                .gap(px(7.))
                .child(
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .bg(dot)
                        .border_3()
                        .border_color(ring),
                )
                .child(
                    div()
                        .font_family(MONO)
                        .text_size(px(12.))
                        .text_color(p.text2)
                        .child(text.clone()),
                )
                .when(chevron, |d| {
                    d.child(
                        Icon::new(IconName::ChevronDown)
                            .size(px(12.))
                            .text_color(p.text3),
                    )
                })
        };
        if self.conn != Conn::Online {
            return h_flex()
                .h(px(26.))
                .px(px(10.))
                .mr_1()
                .rounded_full()
                .bg(p.well)
                .border_1()
                .border_color(p.border)
                .child(pill_body(false))
                .into_any_element();
        }

        let view = cx.entity();
        let host = self.host_input.clone();
        let pp = *p;
        Popover::new("host-popover")
            .anchor(Anchor::TopRight)
            .open(self.pill_open)
            .on_open_change({
                let view = view.clone();
                move |open, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.pill_open = open;
                        cx.notify();
                    });
                }
            })
            .trigger(
                Button::new("conn-pill")
                    .ghost()
                    .rounded(ButtonRounded::Size(px(999.)))
                    .h(px(26.))
                    .px(px(10.))
                    .mr_1()
                    .bg(p.well)
                    .border_1()
                    .border_color(p.border)
                    .tooltip("Change the PS5's IP")
                    .child(pill_body(true)),
            )
            .content(move |_, _, _| {
                let view = view.clone();
                v_flex()
                    .w(px(380.))
                    .gap(px(8.))
                    .child(label("PS5 IP address"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().font_family(MONO).child(Input::new(&host)))
                            .child(
                                Button::new("reconnect")
                                    .primary()
                                    .label("Connect")
                                    .on_click(move |_, window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.pill_open = false;
                                            this.connect(window, cx);
                                        });
                                    }),
                            ),
                    )
                    .child(hint(
                        "On the PS5: Settings → Network → View Connection Status",
                        &pp,
                    ))
            })
            .into_any_element()
    }

    // ------------------------------------------------------------ welcome --

    fn render_welcome(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let connecting = self.conn == Conn::Connecting;
        let error = match &self.conn {
            Conn::Offline(e) => Some(e.clone()),
            _ => None,
        };
        let steps: [(String, String); 4] = [
            (
                "Run your jailbreak on the PS5".into(),
                format!(
                    "It needs an ELF loader on port {}",
                    self.settings.loader_port
                ),
            ),
            (
                "Load ftpsrv".into(),
                format!("FTP on port {}", self.settings.ftp_port),
            ),
            (
                "Enter the PS5's IP above and press Connect".into(),
                "Find it under Settings → Network → View Connection Status".into(),
            ),
            ("Turn off rest mode while downloading".into(), String::new()),
        ];

        v_flex()
            .w_full()
            .max_w(px(500.))
            .mx_auto()
            .relative()
            .overflow_hidden()
            .rounded(px(18.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            .shadow(vec![shadow(p.shadow, 8., 24.)])
            .child(light_bar(p.brand, p.light, p.glow))
            .child(
                v_flex()
                    .px(px(30.))
                    .pt(px(30.))
                    .pb(px(26.))
                    .child(
                        v_flex()
                            .items_center()
                            .child(wordmark(34., p))
                            .child(glow_line(p.brand, p.light, p.glow).w(px(160.)).mt(px(14.)))
                            .child(
                                div()
                                    .mt(px(16.))
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Connect to your PS5"),
                            )
                            .child(
                                div()
                                    .mt(px(4.))
                                    .text_size(px(12.5))
                                    .text_color(p.text2)
                                    .child(
                                        "Downloads run on the console itself, even with this app closed.",
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .mt(px(22.))
                            .gap(px(6.))
                            .child(label("PS5 IP address"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .font_family(MONO)
                                            .child(Input::new(&self.host_input)),
                                    )
                                    .child(
                                        Button::new("connect")
                                            .primary()
                                            .label(if connecting {
                                                "Connecting…"
                                            } else {
                                                "Connect"
                                            })
                                            .loading(connecting)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.connect(window, cx)
                                            })),
                                    ),
                            )
                            .when_some(error, |d, e| {
                                d.child(
                                    h_flex()
                                        .mt(px(4.))
                                        .gap_2()
                                        .items_start()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(8.))
                                        .bg(p.bad_bg)
                                        .text_color(p.bad)
                                        .text_size(px(12.5))
                                        .child(
                                            Icon::new(IconName::CircleX)
                                                .size(px(14.))
                                                .mt(px(1.)),
                                        )
                                        .child(div().flex_1().min_w_0().child(e)),
                                )
                            }),
                    )
                    .child(div().h(px(1.)).bg(p.border).mt(px(22.)).mb(px(8.)))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text3)
                            .child("BEFORE YOU CONNECT"),
                    )
                    .children(steps.into_iter().enumerate().map(|(i, (title, sub))| {
                        h_flex()
                            .mt(px(12.))
                            .gap_3()
                            .items_start()
                            .child(
                                h_flex()
                                    .flex_none()
                                    .size(px(22.))
                                    .rounded_full()
                                    .justify_center()
                                    .bg(p.info_bg)
                                    .text_color(p.brand)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .child(format!("{}", i + 1)),
                            )
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .pt(px(2.))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                                    .when(!sub.is_empty(), |d| d.child(hint(sub, p))),
                            )
                    })),
            )
            .into_any_element()
    }

    // --------------------------------------------------------------- hero --

    fn render_hero(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = self.live_status().cloned() else {
            return self.render_idle(p, cx);
        };
        let expired = s.state == "expired";
        let frac = s.fraction().clamp(0., 1.) as f32;
        let name = if s.name.is_empty() {
            s.out.rsplit('/').next().unwrap_or("").to_string()
        } else {
            s.name.clone()
        };
        let conns = plural(s.connections, "connection", "connections");
        let subtitle = match s.state.as_str() {
            // `connections` is the setting, not a live count: only claim they're
            // still going while bytes are actually arriving.
            "expired" if s.connections > 0 && s.speed > 0. => format!(
                "Link expired · {} still downloading",
                plural(s.connections, "open connection", "open connections")
            ),
            "expired" => "Link expired · waiting for a fresh link".to_string(),
            "starting" => "Starting…".to_string(),
            "stopping" => "Pausing…".to_string(),
            _ => format!("Downloading · {conns}"),
        };
        let (amber_border, amber_bg) = (with_alpha(p.amber, 0.45), with_alpha(p.amber, 0.08));
        let busy = self.busy;
        let show_relink = expired && (self.relink_job.is_none() || self.relink_job == s.job);

        let (done_n, done_u) = split_unit(&human_bytes(s.done as f64));
        let total = human_bytes(s.total as f64);
        let (_, total_u) = split_unit(&total);
        let transferred = if s.total == 0 {
            (format!("{done_n} {done_u}"), String::new())
        } else if done_u == total_u {
            (done_n, format!("/ {total}"))
        } else {
            (format!("{done_n} {done_u}"), format!("/ {total}"))
        };
        let speed = if s.speed > 0. {
            let (n, u) = split_unit(&human_bytes(s.speed));
            (n, format!("{u}/s"))
        } else {
            ("—".to_string(), String::new())
        };
        let eta = match s.eta() {
            Some(d) => human_eta(d),
            None if expired => "Waiting…".to_string(),
            None => "—".to_string(),
        };
        let next = if s.pending > 0 {
            (format!("+{}", s.pending), "queued".to_string())
        } else {
            ("Nothing".to_string(), String::new())
        };

        let (fill_from, fill_to, glow) = if expired {
            (p.amber_dark, p.amber_light, with_alpha(p.amber, 0.35))
        } else {
            (p.fill_from, p.fill_to, p.glow)
        };

        v_flex()
            .relative()
            .overflow_hidden()
            .rounded(px(16.))
            .border_1()
            .border_color(if expired { amber_border } else { p.hero_border })
            .bg(linear_gradient(
                180.,
                linear_color_stop(p.hero_top, 0.),
                linear_color_stop(p.hero_bottom, 1.),
            ))
            .shadow(vec![shadow(p.shadow, 8., 24.)])
            .child(if expired {
                light_bar(p.amber, p.amber_light, with_alpha(p.amber, 0.35))
            } else {
                light_bar(p.brand, p.light, p.glow)
            })
            .child(
                v_flex()
                    .px_5()
                    .pt_5()
                    .pb(px(18.))
                    .child(
                        h_flex()
                            .gap_3()
                            .child(if expired {
                                badge(Icon::new(IconName::TriangleAlert), p.warn, p.warn_bg, 36.)
                            } else {
                                badge(Icon::new(Lucide::ArrowDownToLine), p.brand, p.info_bg, 36.)
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .line_height(px(20.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .mt(px(1.))
                                            .text_size(px(12.5))
                                            .line_height(px(17.))
                                            .text_color(p.text2)
                                            .truncate()
                                            .child(subtitle),
                                    ),
                            )
                            .child(
                                Button::new("pause")
                                    .icon(Icon::new(IconName::Pause))
                                    .label("Pause")
                                    .tooltip("Pause the queue. Progress is kept.")
                                    .loading(busy == Some("stop"))
                                    .disabled(busy.is_some() || s.state == "stopping")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.stop(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("skip")
                                    .ghost()
                                    .icon(Icon::new(Lucide::SkipForward))
                                    .label("Skip")
                                    .tooltip("Move on to the next game. Progress is kept.")
                                    .loading(busy == Some("skip"))
                                    .disabled(busy.is_some())
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.skip(window, cx)),
                                    ),
                            ),
                    )
                    .child(
                        h_flex().mt(px(14.)).justify_end().child(
                            div()
                                .text_size(px(24.))
                                .font_weight(FontWeight::BOLD)
                                .font_features(tabular())
                                .child(format!("{:.1}%", frac * 100.)),
                        ),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .h(px(10.))
                            .rounded_full()
                            .bg(p.track)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac.max(0.01)))
                                    .rounded_full()
                                    .bg(linear_gradient(
                                        90.,
                                        linear_color_stop(fill_from, 0.),
                                        linear_color_stop(fill_to, 1.),
                                    ))
                                    .shadow(vec![shadow(glow, 0., 12.)]),
                            ),
                    )
                    .child(
                        h_flex()
                            .mt(px(14.))
                            .items_start()
                            .child(stat("Transferred", transferred.0, transferred.1, true, p))
                            .child(stat("Speed", speed.0, speed.1, false, p))
                            .child(stat("Time left", eta, String::new(), false, p))
                            .child(stat("Up next", next.0, next.1, false, p)),
                    ),
            )
            .when(show_relink, |d| {
                d.child(
                    v_flex()
                        .px_5()
                        .pt(px(14.))
                        .pb(px(16.))
                        .gap(px(10.))
                        .bg(amber_bg)
                        .rounded_b(px(15.))
                        .border_t_1()
                        .border_color(with_alpha(p.amber, 0.25))
                        .child(StyledText::new(EXPIRED_TEXT).with_highlights([
                            (
                                span(EXPIRED_TEXT, "The link expired. Progress is kept."),
                                HighlightStyle {
                                    color: Some(p.warn),
                                    font_weight: Some(FontWeight::SEMIBOLD),
                                    ..Default::default()
                                },
                            ),
                            (
                                span(EXPIRED_TEXT, "same file"),
                                HighlightStyle {
                                    color: Some(p.text1),
                                    font_weight: Some(FontWeight::SEMIBOLD),
                                    ..Default::default()
                                },
                            ),
                        ]))
                        .text_size(px(12.5))
                        .text_color(p.text2)
                        .child(self.render_relink_row(p, cx)),
                )
            })
            .into_any_element()
    }

    /// Fresh-link input with Paste and Send link.
    fn render_relink_row(&mut self, _p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.relink_input)),
            )
            .child(
                Button::new("relink-paste")
                    .icon(Icon::new(Lucide::ClipboardPaste))
                    .label("Paste")
                    .on_click(cx.listener(|this, _, window, cx| this.paste_relink(window, cx))),
            )
            .child(
                Button::new("relink-send")
                    .warning()
                    .label("Send link")
                    .loading(busy == Some("relink"))
                    .disabled(busy.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.send_relink(window, cx))),
            )
    }

    fn render_idle(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let runner = self.runner();
        let waiting = self
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Queued)
            .count() as u64;
        // Payload 2.1+ stays loaded while paused ("stopped"); older ones exit.
        let paused = match runner {
            Runner::Unknown => false,
            Runner::NotRunning => waiting > 0,
            Runner::Running => self.status.as_ref().is_some_and(|s| s.state == "stopped"),
        };
        let (title, sub, resume): (SharedString, SharedString, bool) = if runner == Runner::Unknown
        {
            (
                "Checking the PS5…".into(),
                "Looking for the downloader.".into(),
                false,
            )
        } else if paused {
            let sub = if waiting > 0 {
                format!(
                    "{} in the queue. Press Resume to carry on.",
                    plural(waiting, "game", "games")
                )
            } else {
                "Press Resume to carry on.".to_string()
            };
            ("Paused".into(), sub.into(), true)
        } else {
            (
                "Nothing downloading".into(),
                "Add a link below. The PS5 starts downloading by itself.".into(),
                false,
            )
        };
        let busy = self.busy;
        card(p)
            .px(px(18.))
            .py_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(if resume {
                        badge(Icon::new(IconName::Pause), p.warn, p.warn_bg, 36.)
                    } else {
                        badge(Icon::new(Lucide::ArrowDownToLine), p.text2, p.hover, 36.)
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .line_height(px(19.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .mt(px(1.))
                                    .text_size(px(12.5))
                                    .line_height(px(17.))
                                    .text_color(p.text2)
                                    .child(sub),
                            ),
                    )
                    .when(resume, |d| {
                        d.child(
                            Button::new("resume")
                                .primary()
                                .icon(Icon::new(IconName::Play))
                                .label("Resume")
                                .loading(busy == Some("resume"))
                                .disabled(busy.is_some())
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.resume(window, cx)),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    // ---------------------------------------------------------------- add --

    fn render_add(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        let has_link = !self.link_input.read(cx).value().trim().is_empty();
        let preview = has_link.then(|| self.out_path(cx).ok()).flatten();
        let conns = self.settings.connections;
        card(p)
            .px_4()
            .py(px(14.))
            .gap_2()
            .child(section("Add to queue").mb(px(2.)))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.link_input)))
                    .child(
                        Button::new("paste")
                            .icon(Icon::new(Lucide::ClipboardPaste))
                            .label("Paste")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.paste_link(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("add")
                            .primary()
                            .icon(Icon::new(IconName::Plus))
                            .label("Add to queue")
                            .loading(busy == Some("add"))
                            .disabled(busy.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(relative(0.36))
                            .flex_none()
                            .font_family(MONO)
                            .child(Input::new(&self.dir_input).prefix(input_label("Folder", p))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.name_input).prefix(input_label("File name", p)),
                        ),
                    )
                    .child(
                        Button::new("conns-chip")
                            .label(format!("{conns} conn"))
                            .tooltip("Parallel connections. Change it in Settings.")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                            ),
                    ),
            )
            .when_some(self.add_error.clone(), |d, e| {
                d.child(
                    h_flex()
                        .gap_2()
                        .text_size(px(12.5))
                        .text_color(p.bad)
                        .items_start()
                        .child(Icon::new(IconName::CircleX).size(px(14.)).mt(px(2.)))
                        .child(div().flex_1().min_w_0().child(e)),
                )
            })
            .when(self.add_error.is_none(), |d| {
                d.when_some(preview, |d, (_, out)| {
                    d.child(
                        h_flex()
                            .gap_1()
                            .text_size(px(11.5))
                            .text_color(p.text3)
                            .child("Saves to")
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_color(p.text2)
                                    .truncate()
                                    .child(out),
                            ),
                    )
                })
            })
    }

    // -------------------------------------------------------------- queue --

    fn render_queue(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        let any_finished = self.jobs.iter().any(|j| j.state != JobState::Queued);
        let count = self.jobs.len();
        let live = self.live_status().cloned();
        let hero_relink = live.as_ref().is_some_and(|s| s.state == "expired")
            && (self.relink_job.is_none() || self.relink_job == live.as_ref().and_then(|s| s.job));
        let mut jobs = self.jobs.clone();
        jobs.sort_by_key(|j| j.num);

        let rows: Vec<AnyElement> = jobs
            .iter()
            .map(|job| {
                let strip = self.relink_job == Some(job.num)
                    && !(hero_relink && live.as_ref().and_then(|s| s.job) == Some(job.num));
                self.render_job(job, live.as_ref(), strip, p, cx)
            })
            .collect();

        card(p)
            .pt_3()
            .px_2()
            .pb_2()
            .child(
                h_flex()
                    .px_2()
                    .pb(px(6.))
                    .gap_2()
                    .child(section("Queue"))
                    .when(count > 0, |d| {
                        d.child(
                            div()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(p.hover)
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text2)
                                .child(count.to_string()),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("clear-finished")
                            .small()
                            .icon(Icon::new(IconName::CircleCheck))
                            .label("Clear finished")
                            .tooltip("Remove done, failed and skipped entries")
                            .loading(busy == Some("clear"))
                            .disabled(busy.is_some() || !any_finished)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.clear_finished(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("clear-all")
                            .danger()
                            .outline()
                            .small()
                            .icon(Icon::new(Lucide::Trash))
                            .label("Empty queue")
                            .tooltip("Stop and remove everything in the queue")
                            .loading(busy == Some("clear-all"))
                            .disabled(busy.is_some() || count == 0)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.confirm_clear_all(window, cx)
                                }),
                            ),
                    ),
            )
            .when(rows.is_empty(), |d| {
                d.child(
                    v_flex()
                        .items_center()
                        .py_8()
                        .gap_2()
                        .child(badge(Icon::new(Lucide::LayoutGrid), p.text3, p.hover, 44.))
                        .child(
                            div()
                                .mt_1()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Your queue is empty"),
                        )
                        .child(
                            div()
                                .max_w(px(360.))
                                .text_center()
                                .text_size(px(12.5))
                                .text_color(p.text2)
                                .child(
                                    "Paste a link above. Your PS5 downloads on its own, even if you close this app.",
                                ),
                        ),
                )
            })
            .children(rows)
    }

    fn render_job(
        &mut self,
        job: &Job,
        live: Option<&Status>,
        strip: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let num = job.num;
        let current = live.filter(|s| s.job == Some(num));
        let busy = self.busy;
        // Visible on a hovered row too (the hover color is `p.hover`).
        let neutral = with_alpha(p.text2, 0.14);
        let status_chip = match (current, job.state) {
            (Some(s), _) if s.state == "expired" => chip("Link expired", p.warn, p.warn_bg),
            (Some(s), _) if s.state == "stopping" => chip("Pausing", p.text2, neutral),
            (Some(s), _) if s.state == "starting" => chip("Starting", p.info, p.info_bg),
            (Some(s), _) => chip(
                format!("Downloading {:.0}%", s.fraction() * 100.),
                p.info,
                p.info_bg,
            ),
            (None, JobState::Queued) => chip("Queued", p.text2, neutral),
            (None, JobState::Done) => chip("Done", p.ok, p.ok_bg),
            (None, JobState::Failed) => chip("Failed", p.bad, p.bad_bg),
            (None, JobState::Skipped) => chip("Skipped", p.text2, neutral),
            (None, JobState::Expired) => chip("Link expired", p.warn, p.warn_bg),
        };
        let can_relink = current.is_some()
            || matches!(
                job.state,
                JobState::Failed | JobState::Skipped | JobState::Expired
            );
        let detail = match (&job.error, job.state) {
            (Some(e), JobState::Failed) => (e.clone(), p.bad),
            _ => (job.out.clone(), p.text3),
        };

        v_flex()
            .child(
                h_flex()
                    .id(("job", num as usize))
                    .gap_3()
                    .px_3()
                    .py(px(9.))
                    .rounded(px(8.))
                    .hover(|s| s.bg(p.hover))
                    .child(
                        div()
                            .w(px(38.))
                            .flex_none()
                            .font_family(MONO)
                            .text_size(px(12.))
                            .text_color(p.text3)
                            .child(format!("{num:04}")),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(job.name().to_string()),
                            )
                            .child(
                                div()
                                    .mt(px(2.))
                                    .font_family(MONO)
                                    .text_size(px(11.5))
                                    .text_color(detail.1)
                                    .truncate()
                                    .child(detail.0),
                            ),
                    )
                    .child(status_chip)
                    .child(
                        h_flex()
                            .flex_none()
                            .w(px(60.))
                            .justify_end()
                            .gap_1()
                            .when(can_relink, |d| {
                                d.child(
                                    Button::new(("relink", num as usize))
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(Lucide::Link))
                                        .tooltip("Give it a fresh link")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_relink(num, window, cx)
                                        })),
                                )
                            })
                            .when(current.is_none(), |d| {
                                d.child(
                                    Button::new(("remove", num as usize))
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(Lucide::Trash))
                                        .tooltip("Remove from the queue")
                                        .disabled(busy.is_some())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.remove(num, window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .when(strip, |d| {
                d.child(
                    v_flex()
                        .mx_3()
                        .mb_2()
                        .p_3()
                        .gap_2()
                        .rounded(px(8.))
                        .bg(with_alpha(p.amber, 0.08))
                        .border_1()
                        .border_color(with_alpha(p.amber, 0.25))
                        .child(
                            h_flex()
                                .text_size(px(12.5))
                                .text_color(p.text2)
                                .child(div().flex_1().child(format!(
                                    "Paste a fresh link for {} (the same file). Progress is kept.",
                                    job.name()
                                )))
                                .child(
                                    Button::new("relink-cancel")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Close))
                                        .tooltip("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.relink_job = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(self.render_relink_row(p, cx)),
                )
            })
            .into_any_element()
    }

    // ------------------------------------------------------------- footer --

    fn render_footer(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let right = match (&self.conn, &self.target) {
            (Conn::Online, Some(t)) => {
                let version = self
                    .status
                    .as_ref()
                    .map(|s| s.version.clone())
                    .filter(|v| !v.is_empty());
                match version {
                    Some(v) => format!("{}:{} · payload {v}", t.host, t.ftp_port),
                    None => format!("{}:{}", t.host, t.ftp_port),
                }
            }
            _ => String::new(),
        };
        h_flex()
            .flex_none()
            .h(px(28.))
            .px(px(14.))
            .justify_between()
            .bg(cx.theme().title_bar)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(11.5))
            .text_color(p.text3)
            .child(format!(
                "ps5dl {} · by Tr1Fecta-7",
                env!("CARGO_PKG_VERSION")
            ))
            .child(div().font_family(MONO).child(right))
    }

    // ------------------------------------------------------------- sheets --

    pub(super) fn settings_sheet(
        &mut self,
        sheet: Sheet,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sheet {
        let p = palette(cx);
        sheet
            .title("Settings")
            .size(px(380.))
            .bg(p.card)
            .child(
                v_flex()
                    .pt_2()
                    .pb_4()
                    .gap_5()
                    .child(
                        v_flex()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(label("Parallel connections"))
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(self.draft_conns.to_string()),
                                    ),
                            )
                            .child(Slider::new(&self.conns_slider))
                            .child(hint(
                                "More connections are usually faster. 8 is a good default; Ethernet helps more than Wi-Fi.",
                                &p,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(6.))
                                    .child(label("FTP port"))
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .child(Input::new(&self.ftp_port_input)),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(6.))
                                    .child(label("ELF loader port"))
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .child(Input::new(&self.loader_port_input)),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(3.))
                                    .child(label("Skip HTTPS certificate checks"))
                                    .child(hint(
                                        "Only if a site's certificate is broken. Less safe.",
                                        &p,
                                    )),
                            )
                            .child(
                                Switch::new("insecure")
                                    .checked(self.draft_insecure)
                                    .accessibility_label("Skip HTTPS certificate checks")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.draft_insecure = *checked;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("settings-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_sheet(cx)),
                    )
                    .child(
                        Button::new("settings-save")
                            .primary()
                            .label("Save")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_settings(window, cx)),
                            ),
                    ),
            )
    }

    pub(super) fn log_sheet(
        &mut self,
        sheet: Sheet,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sheet {
        let p = palette(cx);
        let busy = self.busy;
        let text = self.log_text.clone();
        let lines: Vec<String> = match &text {
            Some(t) if !t.trim().is_empty() => {
                let all: Vec<&str> = t.lines().collect();
                let skip = all.len().saturating_sub(500);
                all[skip..].iter().map(|l| l.to_string()).collect()
            }
            Some(_) => vec!["The log is empty.".into()],
            None => vec!["Loading…".into()],
        };
        sheet.title("PS5 log").size(px(480.)).bg(p.card).child(
            v_flex()
                .pb_4()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(hint("What the downloader on the PS5 has been doing.", &p)),
                        )
                        .child(
                            Button::new("log-copy")
                                .small()
                                .icon(Icon::new(IconName::Copy))
                                .label("Copy")
                                .disabled(text.is_none())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(t) = &this.log_text {
                                        cx.write_to_clipboard(ClipboardItem::new_string(t.clone()));
                                        this.notify_ok("Copied the log.", window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("log-refresh")
                                .small()
                                .icon(Icon::new(IconName::RefreshCw))
                                .label("Refresh")
                                .loading(busy == Some("log"))
                                .disabled(busy.is_some())
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.load_log(window, cx)),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .p_3()
                        .rounded(px(10.))
                        .bg(p.well)
                        .border_1()
                        .border_color(p.border)
                        .font_family(MONO)
                        .text_size(px(11.5))
                        .line_height(px(20.))
                        .text_color(p.text2)
                        .children(lines.into_iter().map(|line| log_line(line, &p))),
                ),
        )
    }
}

/// One log line, with a leading time stamp dimmed.
fn log_line(line: String, p: &Palette) -> AnyElement {
    let is_time = |s: &str| {
        s.len() >= 8
            && s.as_bytes()[..8].iter().enumerate().all(|(i, b)| {
                if i == 2 || i == 5 {
                    *b == b':'
                } else {
                    b.is_ascii_digit()
                }
            })
    };
    if is_time(&line) {
        let (t, rest) = line.split_at(8);
        h_flex()
            .items_start()
            .gap_2()
            .child(div().flex_none().text_color(p.text3).child(t.to_string()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(rest.trim_start().to_string()),
            )
            .into_any_element()
    } else {
        div().child(line).into_any_element()
    }
}
