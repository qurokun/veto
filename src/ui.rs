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
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Hours,
    Minutes,
}
impl Unit {
    fn max(self) -> u8 {
        match self {
            Self::Hours => 24,
            Self::Minutes => 55,
        }
    }
    fn increment(self) -> u8 {
        match self {
            Self::Hours => 1,
            Self::Minutes => 5,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Hours => "h",
            Self::Minutes => "m",
        }
    }
}
#[derive(Default)]
struct LockDuration {
    hours: u8,
    minutes: u8,
}
impl LockDuration {
    fn value(&self, unit: Unit) -> u8 {
        match unit {
            Unit::Hours => self.hours,
            Unit::Minutes => self.minutes,
        }
    }
    fn set(&mut self, unit: Unit, value: u8) {
        let value = value.min(unit.max());
        match unit {
            Unit::Hours => self.hours = value,
            Unit::Minutes => self.minutes = value - value % unit.increment(),
        }
        if self.hours == Unit::Hours.max() {
            self.minutes = 0;
        }
    }
    fn total(&self) -> u32 {
        u32::from(self.hours) * 60 + u32::from(self.minutes)
    }
    fn step(&mut self, unit: Unit, up: bool) {
        if up && self.hours == Unit::Hours.max() {
            return;
        }
        let current = self.value(unit);
        if unit == Unit::Minutes && up && current == unit.max() {
            self.hours += 1;
            self.minutes = 0;
        } else if unit == Unit::Minutes && !up && current == 0 {
            self.hours = self.hours.saturating_sub(1);
            self.minutes = unit.max();
        } else {
            self.set(
                unit,
                if up {
                    current + unit.increment()
                } else {
                    current.checked_sub(unit.increment()).unwrap_or(unit.max())
                },
            );
        }
    }
}
struct Panel {
    input: DomainField,
    focus: FocusHandle,
    duration: LockDuration,
    picker: Option<Unit>,
    picker_focus: FocusHandle,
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
            duration: LockDuration::default(),
            picker: None,
            picker_focus: cx.focus_handle(),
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
    fn can_change_session(&self, start: bool) -> bool {
        self.pending.is_none()
            && !matches!(self.state, State::Locked(_))
            && (!start || self.duration.total() > 0)
    }
    fn change_session(&mut self, start: bool, cx: &mut Context<Self>) {
        if !self.can_change_session(start) {
            return;
        }
        let minutes = self.duration.total();
        self.picker = None;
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
        .py(px(6.))
        .rounded_lg()
        .border_1()
        .cursor_pointer()
        .text_sm()
        .bg(rgb(if primary { INK } else { 0xffffff }))
        .text_color(rgb(if primary { 0xffffff } else { INK }))
        .border_color(rgb(if primary { INK } else { LINE }))
        .hover(move |e| e.bg(rgb(if primary { 0x383838 } else { 0xf3f3f3 })))
        .child(label)
}

struct VisibilityHint(&'static str);
impl Render for VisibilityHint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .bg(rgb(INK))
            .text_color(rgb(0xffffff))
            .text_xs()
            .px_2()
            .py_1()
            .child(self.0)
    }
}

fn visibility_icon(hide: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut eye = PathBuilder::stroke(px(1.5));
            eye.move_to(at(1.5, 10.));
            eye.cubic_bezier_to(at(18.5, 10.), at(6., 2.5), at(14., 2.5));
            eye.cubic_bezier_to(at(1.5, 10.), at(14., 17.5), at(6., 17.5));
            eye.close();
            if hide {
                eye.move_to(at(2., 2.));
                eye.line_to(at(18., 18.));
            } else {
                let radius = point(px(2.4), px(2.4));
                eye.move_to(at(7.6, 10.));
                eye.arc_to(radius, px(0.), false, true, at(12.4, 10.));
                eye.arc_to(radius, px(0.), false, true, at(7.6, 10.));
                eye.close();
            }
            if let Ok(path) = eye.build() {
                window.paint_path(path, rgb(MUTED));
            }
        },
    )
    .size(px(20.))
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
impl Panel {
    fn duration_control(&self, unit: Unit, cx: &Context<Self>) -> Div {
        let value = self.duration.value(unit);
        let label = unit.label();
        let open = self.picker == Some(unit) && self.pending.is_none();
        div()
            .relative()
            .flex()
            .items_center()
            .border_1()
            .border_color(rgb(LINE))
            .rounded_md()
            .bg(rgb(0xffffff))
            .child(
                div()
                    .id(("duration-value", unit as usize))
                    .cursor_pointer()
                    .px_2()
                    .py(px(3.))
                    .text_sm()
                    .child(format!("{value:02} {label}"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.picker = if open { None } else { Some(unit) };
                            if !open {
                                view.picker_focus.focus(window);
                            }
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .border_l_1()
                    .border_color(rgb(LINE))
                    .children([(true, "▴"), (false, "▾")].into_iter().map(|(up, arrow)| {
                        let enabled = !up || self.duration.hours < Unit::Hours.max();
                        div()
                            .id((label, usize::from(up)))
                            .w(px(22.))
                            .h(px(16.))
                            .flex()
                            .justify_center()
                            .items_center()
                            .text_xs()
                            .child(arrow)
                            .when(!enabled, |b| b.text_color(rgb(0xbbbbbb)))
                            .when(enabled, |b| {
                                b.cursor_pointer().hover(|b| b.bg(rgb(0xeeeeee))).on_click(
                                    cx.listener(move |view, _, _, cx| {
                                        view.duration.step(unit, up);
                                        cx.notify();
                                    }),
                                )
                            })
                    })),
            )
            .when(open, |control| {
                control.child(
                    div().absolute().top_full().left_0().child(deferred(
                        anchored()
                            .snap_to_window_with_margin(px(8.))
                            .offset(point(px(0.), px(5.)))
                            .child(self.options(unit, cx)),
                    )),
                )
            })
    }
    fn options(&self, unit: Unit, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id(("duration-options", unit as usize))
            .track_focus(&self.picker_focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    view.picker = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(move |view, _, _, cx| {
                if view.picker == Some(unit) {
                    view.picker = None;
                    cx.notify();
                }
            }))
            .occlude()
            .w(px(200.))
            .max_h(px(160.))
            .overflow_y_scroll()
            .bg(rgb(0xffffff))
            .shadow_md()
            .border_1()
            .border_color(rgb(LINE))
            .rounded_lg()
            .child(
                div().flex().flex_wrap().p_1().children(
                    (0..=unit.max())
                        .step_by(usize::from(unit.increment()))
                        .filter(|&value| {
                            unit == Unit::Hours
                                || self.duration.hours < Unit::Hours.max()
                                || value == 0
                        })
                        .map(|value| {
                            let selected = self.duration.value(unit) == value;
                            div()
                                .id(("choose-duration", usize::from(value)))
                                .w(px(37.))
                                .h(px(25.))
                                .flex()
                                .justify_center()
                                .items_center()
                                .rounded_md()
                                .cursor_pointer()
                                .text_sm()
                                .when_else(
                                    selected,
                                    |b| b.bg(rgb(INK)).text_color(rgb(0xffffff)),
                                    |b| b.hover(|b| b.bg(rgb(0xeeeeee))),
                                )
                                .child(format!("{value:02}"))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.duration.set(unit, value);
                                    view.picker = None;
                                    cx.notify();
                                }))
                        }),
                ),
            )
    }
    fn domain_input(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let field = &self.input;
        let focus = &self.focus;
        let focused = focus.is_focused(window);
        let r = field.range();
        let t = &field.text;
        let caret = || div().w(px(1.)).h(px(17.)).bg(rgb(INK));
        let owner = cx.entity();
        let field_focus = focus.clone();
        let click_focus = focus.clone();
        div()
            .relative()
            .id("domain")
            .track_focus(focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .h(px(34.))
            .px_3()
            .bg(rgb(if focused { 0xffffff } else { 0xf8f8f8 }))
            .border_1()
            .border_color(rgb(if focused { INK } else { LINE }))
            .rounded_lg()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, w, cx| {
                    click_focus.focus(w);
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
            .when(focused && field.cursor == r.start, |d| d.child(caret()))
            .child(
                div()
                    .when(focused, |d| d.bg(rgb(0xd4d4d4)))
                    .child(t[r.clone()].to_owned()),
            )
            .when(focused && !r.is_empty() && field.cursor == r.end, |d| {
                d.child(caret())
            })
            .child(t[r.end..].to_owned())
            .when(t.is_empty(), |d| {
                d.child(div().text_color(rgb(MUTED)).child("Domain or URL"))
            })
    }
}
impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, action) = match self.state {
            State::Running => ("Blocking", "Stop"),
            State::Stopped => ("Stopped", "Start"),
            State::Locked(_) => ("Blocking", "Locked"),
            State::Incomplete => ("Recovery needed", "Restore settings"),
        };
        let input = self.domain_input(window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(INK))
            .font_family("Segoe UI")
            .p_5()
            .gap_3()
            .child(
                div().flex().items_center().justify_between().child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .justify_between()
                        .child(div().text_3xl().font_weight(FontWeight::BOLD).child("veto"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .bg(rgb(0xf3f3f3))
                                .rounded_full()
                                .px_3()
                                .py(px(3.))
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(div().size_2().rounded_full().bg(rgb(
                                    if matches!(self.state, State::Running | State::Locked(_)) {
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
                ),
            )
            .when(!matches!(self.state, State::Locked(_)), |panel| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .bg(rgb(0xf7f7f7))
                        .border_1()
                        .border_color(rgb(0xe8e8e8))
                        .rounded_lg()
                        .px_3()
                        .py(px(9.))
                        .when(
                            matches!(self.state, State::Stopped | State::Running),
                            |row| {
                                row.child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .items_center()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(div().text_sm().child("Time lock"))
                                        .child(self.duration_control(Unit::Hours, cx))
                                        .child(self.duration_control(Unit::Minutes, cx)),
                                )
                            },
                        )
                        .when(
                            self.state == State::Running
                                && self.duration.total() > 0
                                && self.pending.is_none(),
                            |row| {
                                row.child(button("lock-running", "Lock", false).on_click(
                                    cx.listener(|v, _, _, cx| v.change_session(true, cx)),
                                ))
                            },
                        )
                        .child(
                            button("toggle", self.pending.unwrap_or(action), true).when_else(
                                self.can_change_session(self.state == State::Stopped),
                                |b| {
                                    b.on_click(cx.listener(|v, _, _, cx| {
                                        v.change_session(v.state == State::Stopped, cx)
                                    }))
                                },
                                |b| {
                                    b.cursor(CursorStyle::Arrow)
                                        .opacity(0.4)
                                        .hover(|b| b.bg(rgb(INK)))
                                },
                            ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Blocked sites ({})", self.rules.len())),
                    )
                    .when(!self.rules.is_empty(), |d| {
                        let hint = if self.show_sites {
                            "Hide sites"
                        } else {
                            "Show sites"
                        };
                        d.child(
                            div()
                                .id("site-visibility")
                                .size(px(30.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|b| b.bg(rgb(0xf2f2f2)))
                                .tooltip(move |_, cx| cx.new(|_| VisibilityHint(hint)).into())
                                .child(visibility_icon(self.show_sites))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.show_sites = !v.show_sites;
                                    if !v.show_sites {
                                        // A rule operation error can include the domain name.
                                        v.error = None;
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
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
            .child(div().id("rules").flex_1().overflow_y_scroll().children(
                self.rules.iter().enumerate().map(|(i, domain)| {
                    div()
                        .min_h(px(42.))
                        .mb_1()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded_md()
                        .bg(rgb(0xf7f7f7))
                        .when_else(
                            self.show_sites,
                            |row| {
                                let name = domain.clone();
                                row.child(div().flex_1().truncate().child(domain.clone()))
                                    .when(!matches!(self.state, State::Locked(_)), |row| {
                                        row.child(
                                            div()
                                                .id(("unblock", i))
                                                .size(px(30.))
                                                .flex_none()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_full()
                                                .cursor_pointer()
                                                .text_lg()
                                                .text_color(rgb(MUTED))
                                                .hover(|b| b.bg(rgb(0xe8e8e8)).text_color(rgb(INK)))
                                                .child("×")
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    v.update_rule(&name, false, cx)
                                                })),
                                        )
                                    })
                            },
                            |row| row.child(site_mask()),
                        )
                }),
            ))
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
        let bounds = Bounds::centered(None, size(px(460.), px(500.)), cx);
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
    fn duration_picker_caps_at_one_day() {
        use super::{LockDuration, Unit};
        let mut d = LockDuration::default();
        assert_eq!(d.total(), 0);
        d.set(Unit::Hours, 1);
        d.set(Unit::Minutes, 30);
        assert_eq!(d.total(), 90);
        d.set(Unit::Minutes, 59);
        assert_eq!(d.value(Unit::Minutes), 55);
        d.set(Unit::Hours, 24);
        d.set(Unit::Minutes, 5);
        assert_eq!(d.total(), 1440);
    }

    #[test]
    fn minute_steps_carry_and_borrow_at_hour_boundaries() {
        use super::{LockDuration, Unit};
        let mut duration = LockDuration::default();
        duration.step(Unit::Minutes, false);
        assert_eq!((duration.hours, duration.minutes), (0, 55));
        duration.step(Unit::Minutes, true);
        assert_eq!((duration.hours, duration.minutes), (1, 0));
        duration.step(Unit::Minutes, false);
        assert_eq!((duration.hours, duration.minutes), (0, 55));
        duration.set(Unit::Hours, 23);
        duration.step(Unit::Minutes, true);
        duration.step(Unit::Minutes, true);
        assert_eq!((duration.hours, duration.minutes), (24, 0));
        duration.step(Unit::Minutes, false);
        assert_eq!((duration.hours, duration.minutes), (23, 55));
        duration.step(Unit::Minutes, false);
        assert_eq!(duration.minutes, 50);
    }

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
