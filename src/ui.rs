use gpui::{prelude::*, *};
use std::{collections::BTreeSet, time::Duration};
use veto::{
    lifecycle::{self, State},
    policy::site_domain,
};

const INK: u32 = 0x171717;
const MUTED: u32 = 0x606060;
const LINE: u32 = 0xd6d6d6;

// The policy accepts ASCII DNS names (including Punycode). Keeping the field
// ASCII also makes caret positions identical to byte offsets.
#[derive(Default)]
struct DomainField {
    text: String,
    cursor: usize,
    anchor: usize,
    marked: Option<std::ops::Range<usize>>,
}
impl DomainField {
    fn range(&self) -> std::ops::Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }
    fn replace(&mut self, s: &str) -> bool {
        let range = self.range();
        // A pasted address can contain a long or Unicode path. Keep just the host
        // when it replaces the whole field, so the user sees what will be blocked.
        let host = if range == (0..self.text.len()) && s.contains("://") {
            site_domain(s).ok()
        } else {
            None
        };
        let s = host.as_deref().unwrap_or(s);
        if !s.bytes().all(|c| c.is_ascii_graphic()) {
            return false;
        }
        let next = range.start + s.len();
        if self.text.len() - range.len() + s.len() > 65536 {
            return false;
        }
        self.text.replace_range(range, s);
        self.cursor = next;
        self.anchor = next;
        true
    }
    fn move_to(&mut self, where_to: usize, select: bool) {
        self.cursor = where_to;
        if !select {
            self.anchor = where_to;
        }
    }
}
struct Panel {
    input: DomainField,
    focus: FocusHandle,
    rules: BTreeSet<String>,
    show_sites: bool,
    state: State,
    pending: Option<&'static str>,
    error: Option<String>,
}
impl Panel {
    fn load() -> Result<(BTreeSet<String>, State), String> {
        let load = || -> anyhow::Result<_> { Ok((lifecycle::rules()?, lifecycle::state()?)) };
        load().map_err(|e| format!("{e:#}"))
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        match Self::load() {
            Ok((rules, state)) => {
                if rules != self.rules || state != self.state {
                    self.rules = rules;
                    self.state = state;
                    cx.notify();
                }
            }
            Err(e) => {
                if self.error.as_ref() != Some(&e) {
                    self.error = Some(e);
                    cx.notify();
                }
            }
        }
    }
    fn new(cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            input: DomainField::default(),
            focus: cx.focus_handle(),
            rules: BTreeSet::new(),
            show_sites: false,
            state: State::Stopped,
            pending: None,
            error: None,
        };
        panel.refresh(cx);
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if view
                    .update(cx, |view, cx| {
                        if view.pending.is_none() {
                            view.refresh(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        panel
    }
    fn update_rule(&mut self, name: &str, block: bool, cx: &mut Context<Self>) {
        let result = lifecycle::update(name, block);
        self.error = result.as_ref().err().map(|e| format!("{e:#}"));
        if block && result.is_ok() {
            self.input = DomainField::default();
        }
        self.refresh(cx);
        cx.notify();
    }
    fn toggle(&mut self, minutes: u32, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        let start = self.state == State::Stopped;
        self.pending = Some(if start { "Starting…" } else { "Stopping…" });
        self.error = None;
        cx.notify();
        let (sender, mut messages) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let result = if start {
                let _ = sender.send(Ok("Starting service protection…"));
                lifecycle::start(minutes)
            } else {
                lifecycle::stop()
            };
            if let Err(error) = result {
                let _ = sender.send(Err(format!("{error:#}")));
            }
        });
        cx.spawn(async move |view, cx| {
            let mut error = None;
            while let Some(message) = messages.recv().await {
                match message {
                    Ok(label) => {
                        let _ = view.update(cx, |view, cx| {
                            view.pending = Some(label);
                            cx.notify();
                        });
                    }
                    Err(message) => error = Some(message),
                }
            }
            let _ = view.update(cx, |view, cx| {
                view.pending = None;
                view.error = error;
                view.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn edit(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let ctrl = key.modifiers.control;
        let shift = key.modifiers.shift;
        let field = &mut self.input;
        let range = field.range();
        match key.key.as_str() {
            "a" if ctrl => {
                field.anchor = 0;
                field.cursor = field.text.len();
            }
            "v" if ctrl => {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text())
                    && !field.replace(text.trim())
                {
                    self.error = Some("Enter an ASCII domain name or paste a URL.".into());
                }
            }
            "c" | "x" if ctrl => {
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(field.text[range].into()));
                    if key.key == "x" {
                        field.replace("");
                    }
                }
            }
            "left" => field.move_to(
                if !shift && !range.is_empty() {
                    range.start
                } else {
                    field.cursor.saturating_sub(1)
                },
                shift,
            ),
            "right" => field.move_to(
                if !shift && !range.is_empty() {
                    range.end
                } else {
                    (field.cursor + 1).min(field.text.len())
                },
                shift,
            ),
            "home" => field.move_to(0, shift),
            "end" => field.move_to(field.text.len(), shift),
            "backspace" => {
                if range.is_empty() {
                    field.anchor = field.cursor.saturating_sub(1);
                }
                field.replace("");
            }
            "delete" => {
                if range.is_empty() {
                    field.anchor = (field.cursor + 1).min(field.text.len());
                }
                field.replace("");
            }
            "enter" => {
                let name = field.text.clone();
                self.update_rule(&name, true, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}
impl EntityInputHandler for Panel {
    fn text_for_range(
        &mut self,
        r: std::ops::Range<usize>,
        actual: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let s = self.input.text.get(r.clone())?;
        *actual = Some(r);
        Some(s.to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.input.range(),
            reversed: self.input.cursor < self.input.anchor,
        })
    }
    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.input.marked.clone()
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.input.marked = None;
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(r) = range.or(self.input.marked.take()) {
            self.input.anchor = r.start.min(self.input.text.len());
            self.input.cursor = r.end.min(self.input.text.len());
        }
        if !self.input.replace(text) {
            self.error = Some("Enter an ASCII domain name or paste a URL.".into());
        }
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selection: Option<std::ops::Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = range
            .or(self.input.marked.take())
            .unwrap_or_else(|| self.input.range());
        let start = target.start.min(self.input.text.len());
        self.replace_text_in_range(Some(target), text, w, cx);
        if !text.is_empty() && self.input.text.get(start..self.input.cursor) == Some(text) {
            self.input.marked = Some(start..self.input.cursor);
            if let Some(sel) = selection {
                self.input.anchor = start + sel.start.min(text.len());
                self.input.cursor = start + sel.end.min(text.len());
            }
        }
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
fn button(id: impl Into<ElementId>, label: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_4()
        .py_2()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .text_sm()
        .bg(rgb(if primary { INK } else { 0xffffff }))
        .text_color(rgb(if primary { 0xffffff } else { INK }))
        .border_color(rgb(if primary { INK } else { LINE }))
        .hover(move |e| e.bg(rgb(if primary { 0x383838 } else { 0xf3f3f3 })))
        .child(label)
}

fn site_mask() -> impl IntoElement {
    // An opaque, fixed-size pattern reveals neither the hostname nor its length.
    const TILES: [&[u8]; 3] = [
        b"1232101232210123",
        b"2123210321232121",
        b"3210123212101232",
    ];
    const SHADES: [u32; 4] = [0xc2c2c2, 0xcacaca, 0xd2d2d2, 0xdadada];
    let tile = px(5.);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for (y, row) in TILES.iter().enumerate() {
                for (x, shade) in row.iter().enumerate() {
                    let origin = bounds.origin + point(tile * x as f32, tile * y as f32);
                    window.paint_quad(fill(
                        Bounds::new(origin, size(tile, tile)),
                        rgb(SHADES[(shade - b'0') as usize]),
                    ));
                }
            }
        },
    )
    .w(tile * TILES[0].len() as f32)
    .h(tile * TILES.len() as f32)
}
impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, action) = match self.state {
            State::Running => ("Blocking", "Stop"),
            State::Stopped => ("Stopped", "Start"),
            State::Locked(_) => ("Blocking", "Locked"),
            State::Incomplete => ("Recovery needed", "Restore settings"),
        };
        let focused = self.focus.is_focused(window);
        let r = self.input.range();
        let t = &self.input.text;
        let caret = || div().w(px(1.)).h(px(17.)).bg(rgb(INK));
        let owner = cx.entity();
        let field_focus = self.focus.clone();
        let input = div()
            .relative()
            .id("domain")
            .track_focus(&self.focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .h(px(38.))
            .px_3()
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(if focused { INK } else { LINE }))
            .rounded_md()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    v.focus.focus(w);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(Self::edit))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &field_focus,
                            ElementInputHandler::new(bounds, owner),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(t[..r.start].to_owned())
            .when(focused && self.input.cursor == r.start, |d| {
                d.child(caret())
            })
            .child(
                div()
                    .when(focused, |d| d.bg(rgb(0xd4d4d4)))
                    .child(t[r.clone()].to_owned()),
            )
            .when(
                focused && !r.is_empty() && self.input.cursor == r.end,
                |d| d.child(caret()),
            )
            .child(t[r.end..].to_owned())
            .when(t.is_empty(), |d| {
                d.child(div().text_color(rgb(MUTED)).child("Domain or URL"))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(INK))
            .font_family("Yu Gothic UI")
            .p_6()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().text_3xl().font_weight(FontWeight::BOLD).child("veto"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_sm()
                                    .text_color(rgb(MUTED))
                                    .child(div().size_2().rounded_full().bg(rgb(
                                        if self.state == State::Running {
                                            INK
                                        } else {
                                            0x888888
                                        },
                                    )))
                                    .child(match self.state {
                                        State::Locked(mins) => format!("Locked · {mins} min"),
                                        _ => status.to_string(),
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .when(
                                self.state == State::Stopped && self.pending.is_none(),
                                |d| {
                                    d.child(
                                        button("lock", "Lock 1h", false)
                                            .on_click(cx.listener(|v, _, _, cx| v.toggle(60, cx))),
                                    )
                                },
                            )
                            .child(button("toggle", self.pending.unwrap_or(action), true).when(
                                self.pending.is_none() && !matches!(self.state, State::Locked(_)),
                                |b| b.on_click(cx.listener(|v, _, _, cx| v.toggle(0, cx))),
                            )),
                    ),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .pt_5()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Block a site"),
            )
            .child(div().flex().items_center().gap_2().child(input).child(
                button("add", "Add", false).on_click(cx.listener(|v, _, _, cx| {
                    let name = v.input.text.clone();
                    v.update_rule(&name, true, cx);
                })),
            ))
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(INK))
                        .child(format!("Error: {error}")),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(format!("Blocked sites ({})", self.rules.len())),
                    )
                    .when(!self.rules.is_empty(), |d| {
                        let label = if self.show_sites { "Hide" } else { "Show" };
                        d.child(
                            button("site-visibility", label, false).on_click(cx.listener(
                                |v, _, _, cx| {
                                    v.show_sites = !v.show_sites;
                                    if !v.show_sites {
                                        // A rule operation error can include the domain name.
                                        v.error = None;
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .id("rules")
                    .flex_1()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .when(self.rules.is_empty(), |d| {
                        d.child(
                            div()
                                .py_5()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("No blocked sites yet."),
                        )
                    })
                    .children(self.rules.iter().enumerate().map(|(i, domain)| {
                        div()
                            .min_h(px(56.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .when_else(
                                self.show_sites,
                                |row| {
                                    let name = domain.clone();
                                    row.child(div().flex_1().truncate().child(domain.clone()))
                                        .child(button(("unblock", i), "Unblock", false).on_click(
                                            cx.listener(move |v, _, _, cx| {
                                                v.update_rule(&name, false, cx)
                                            }),
                                        ))
                                },
                                |row| row.child(site_mask()),
                            )
                    })),
            )
    }
}
pub fn run() {
    Application::new().run(move |cx| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(560.), px(520.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(390.), px(320.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("veto".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let panel = cx.new(|cx| Panel::new(cx));
                let current = panel.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    current
                        .upgrade()
                        .is_none_or(|p| p.read(cx).pending.is_none())
                });
                panel
            },
        )
        .expect("open veto window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::DomainField;

    #[test]
    fn pasting_a_url_shows_the_domain_that_will_be_registered() {
        let mut field = DomainField::default();
        assert!(field.replace("https://x.com"));
        assert_eq!(field.text, "x.com");
        field.anchor = 0;
        assert!(field.replace(&format!(
            "https://news.example.org/{}",
            "résumé".repeat(200)
        )));
        assert_eq!(field.text, "news.example.org");
        assert_eq!(field.range(), field.text.len()..field.text.len());
    }
}
