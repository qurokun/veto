mod glass;
use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    collections::BTreeSet,
    rc::Rc,
    time::{Duration, Instant},
};
use veto::{
    lifecycle::{self, State},
    policy::site_domain,
};

#[derive(Clone, Copy)]
struct Palette {
    ink: u32,
    muted: u32,
    line: u32,
    control: u32,
    card: u32,
    backdrop_tint: u32,
    hover: u32,
    inverse: u32,
    primary_hover: u32,
    selection: u32,
    mask: [u32; 4],
}

impl Palette {
    fn for_window(appearance: WindowAppearance) -> Self {
        if matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                ink: 0xf2f2f2,
                muted: 0xbdbdbd,
                line: 0x515151,
                control: 0x373737,
                card: 0x303030,
                backdrop_tint: 0x1b202c85,
                hover: 0x464646,
                inverse: 0x181818,
                primary_hover: 0xd7d7d7,
                selection: 0x595959,
                mask: [0x525252, 0x595959, 0x606060, 0x676767],
            }
        } else {
            Self {
                ink: 0x171717,
                muted: 0x606060,
                line: 0xd6d6d6,
                control: 0xffffff,
                card: 0xf7f7f7,
                backdrop_tint: 0xf3f6fa44,
                hover: 0xeeeeee,
                inverse: 0xffffff,
                primary_hover: 0x383838,
                selection: 0xd4d4d4,
                mask: [0xc2c2c2, 0xcacaca, 0xd2d2d2, 0xdadada],
            }
        }
    }
}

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
    glass: Option<std::sync::Arc<RenderImage>>,
    has_backdrop: bool,
    list_scroll: ScrollHandle,
    thumb_grab: Rc<Cell<Option<Pixels>>>,
    popup_slide: Option<PopupSlide>,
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
            glass: None,
            has_backdrop: false,
            list_scroll: ScrollHandle::new(),
            thumb_grab: Rc::default(),
            popup_slide: None,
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
    fn can_change_session(&self) -> bool {
        self.pending.is_none() && !matches!(self.state, State::Locked(_))
    }
    fn change_session(&mut self, start: bool, cx: &mut Context<Self>) {
        if !self.can_change_session() {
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
fn button(
    p: Palette,
    id: impl Into<ElementId>,
    label: &'static str,
    primary: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_4()
        .py(px(6.))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .text_sm()
        .bg(rgba(if primary {
            (p.ink << 8) | 0xff
        } else {
            (p.control << 8) | 0x90
        }))
        .text_color(rgb(if primary { p.inverse } else { p.ink }))
        .border_color(rgba(if primary {
            (p.ink << 8) | 0xff
        } else {
            (p.line << 8) | 0x50
        }))
        .hover(move |e| e.bg(rgb(if primary { p.primary_hover } else { p.card })))
        .child(label)
}

struct VisibilityHint(&'static str);
impl Render for VisibilityHint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window.appearance());
        div()
            .rounded_md()
            .bg(rgb(p.ink))
            .text_color(rgb(p.inverse))
            .text_xs()
            .px_2()
            .py_1()
            .child(self.0)
    }
}

fn visibility_icon(p: Palette, hide: bool) -> impl IntoElement {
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
                window.paint_path(path, rgb(p.muted));
            }
        },
    )
    .size(px(20.))
}

fn site_mask(p: Palette) -> impl IntoElement {
    // An opaque, fixed-size pattern reveals neither the hostname nor its length.
    const TILES: [&[u8]; 3] = [
        b"1232101232210123",
        b"2123210321232121",
        b"3210123212101232",
    ];
    let tile = px(5.);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for (y, row) in TILES.iter().enumerate() {
                for (x, shade) in row.iter().enumerate() {
                    let origin = bounds.origin + point(tile * x as f32, tile * y as f32);
                    window.paint_quad(fill(
                        Bounds::new(origin, size(tile, tile)),
                        rgb(p.mask[(shade - b'0') as usize]),
                    ));
                }
            }
        },
    )
    .w(tile * TILES[0].len() as f32)
    .h(tile * TILES.len() as f32)
}
impl Panel {
    fn duration_control(&self, p: Palette, unit: Unit, cx: &Context<Self>) -> Div {
        let value = self.duration.value(unit);
        let label = unit.label();
        let open = self.picker == Some(unit) && self.pending.is_none();
        div()
            .relative()
            .flex()
            .items_center()
            .border_1()
            .border_color(rgb(p.line))
            .rounded_md()
            .bg(rgba((p.control << 8) | 0x90))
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
                    .border_color(rgb(p.line))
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
                            .when(!enabled, |b| b.text_color(rgb(p.muted)))
                            .when(enabled, |b| {
                                b.cursor_pointer()
                                    .hover(move |b| b.bg(rgb(p.hover)))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.duration.step(unit, up);
                                        cx.notify();
                                    }))
                            })
                    })),
            )
            .when(open, |control| {
                control.child(
                    div().absolute().top_full().left_0().child(deferred(
                        anchored()
                            .snap_to_window_with_margin(px(8.))
                            .offset(point(px(0.), px(5.)))
                            .child(self.options(p, unit, cx)),
                    )),
                )
            })
    }
    fn options(&self, p: Palette, unit: Unit, cx: &Context<Self>) -> Stateful<Div> {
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
            .bg(rgb(p.control))
            .shadow_md()
            .border_1()
            .border_color(rgb(p.line))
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
                                    |b| b.bg(rgb(p.ink)).text_color(rgb(p.inverse)),
                                    |b| b.hover(move |b| b.bg(rgb(p.hover))),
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
        let p = Palette::for_window(window.appearance());
        let field = &self.input;
        let focus = &self.focus;
        let focused = focus.is_focused(window);
        let r = field.range();
        let t = &field.text;
        let caret = || div().w(px(1.)).h(px(17.)).bg(rgb(p.ink));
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
            .bg(rgba((p.control << 8) | if focused { 0xc8 } else { 0x86 }))
            .border_1()
            .border_color(rgba(if focused {
                (p.ink << 8) | 0xb0
            } else {
                (p.line << 8) | 0x50
            }))
            .rounded_full()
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
                    .when(focused, |d| d.bg(rgb(p.selection)))
                    .child(t[r.clone()].to_owned()),
            )
            .when(focused && !r.is_empty() && field.cursor == r.end, |d| {
                d.child(caret())
            })
            .child(t[r.end..].to_owned())
            .when(t.is_empty(), |d| {
                d.child(div().text_color(rgb(p.muted)).child("Domain or URL"))
            })
    }
}
impl Panel {
    fn list_scrollbar(&self, palette: Palette) -> impl IntoElement {
        let scroll = self.list_scroll.clone();
        let grab = self.thumb_grab.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |track, hit, window, _| {
                let range = scroll.max_offset().height;
                let height = track.size.height;
                if range <= px(0.) || height <= px(1.) {
                    grab.set(None);
                    return;
                }
                let thumb = (height * (height / (height + range)))
                    .max(px(22.))
                    .min(height);
                let travel = height - thumb;
                if travel <= px(0.) {
                    return;
                }
                let top = track.top() + travel * (-scroll.offset().y / range).clamp(0., 1.);
                let bounds = Bounds::new(point(track.left() + px(3.), top), size(px(4.), thumb));
                window.paint_quad(
                    fill(bounds, rgba((palette.muted << 8) | 0xa3)).corner_radii(px(2.)),
                );

                let move_thumb = move |y: Pixels, offset: Pixels| {
                    let fraction = ((y - track.top() - offset) / travel).clamp(0., 1.);
                    scroll.set_offset(point(px(0.), -range * fraction));
                };
                let drag = grab.clone();
                let seek = move_thumb.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && ev.button == MouseButton::Left
                        && hit.is_hovered(window)
                    {
                        let y = ev.position.y;
                        let offset = if y >= top && y <= top + thumb {
                            y - top
                        } else {
                            thumb / 2.
                        };
                        drag.set(Some(offset));
                        seek(y, offset);
                        window.refresh();
                        cx.stop_propagation();
                    }
                });
                let drag = grab.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture
                        && let Some(offset) = drag.get()
                    {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            move_thumb(ev.position.y, offset);
                            window.refresh();
                        } else {
                            drag.set(None);
                        }
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, _, _, _| {
                    if ev.button == MouseButton::Left {
                        grab.set(None);
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(-12.))
        .w(px(10.))
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window.appearance());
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
            .bg(rgba(if self.has_backdrop {
                p.backdrop_tint
            } else {
                (p.card << 8) | 0xff
            }))
            .text_color(rgb(p.ink))
            .font_family("Segoe UI Variable Text")
            .p_5()
            .gap_3()
            .when_some(self.glass.clone(), |panel, lens| {
                panel
                    .child(
                        img(lens)
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .bg(linear_gradient(
                                140.,
                                linear_color_stop(rgba((p.control << 8) | 0x59), 0.),
                                linear_color_stop(rgba((p.card << 8) | 0x1f), 1.),
                            )),
                    )
            })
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
                                .bg(rgba((p.card << 8) | 0x78))
                                .rounded_full()
                                .px_3()
                                .py(px(3.))
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(div().size_2().rounded_full().bg(rgb(
                                    if matches!(self.state, State::Running | State::Locked(_)) {
                                        p.ink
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
                                        .child(self.duration_control(p, Unit::Hours, cx))
                                        .child(self.duration_control(p, Unit::Minutes, cx)),
                                )
                            },
                        )
                        .when(
                            self.state == State::Running
                                && self.duration.total() > 0
                                && self.pending.is_none(),
                            |row| {
                                row.child(button(p, "lock-running", "Lock", false).on_click(
                                    cx.listener(|v, _, _, cx| v.change_session(true, cx)),
                                ))
                            },
                        )
                        .child(
                            button(p, "toggle", self.pending.unwrap_or(action), true).when_else(
                                self.can_change_session(),
                                |b| {
                                    b.on_click(cx.listener(|v, _, _, cx| {
                                        v.change_session(v.state == State::Stopped, cx)
                                    }))
                                },
                                |b| {
                                    b.cursor(CursorStyle::Arrow)
                                        .opacity(0.4)
                                        .hover(move |b| b.bg(rgb(p.ink)))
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
                                .hover(move |b| b.bg(rgb(p.hover)))
                                .tooltip(move |_, cx| cx.new(|_| VisibilityHint(hint)).into())
                                .child(visibility_icon(p, self.show_sites))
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
                button(p, "add", "Add", false).on_click(cx.listener(|v, _, _, cx| {
                    let name = v.input.text.clone();
                    v.update_rule(&name, true, cx);
                })),
            ))
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.ink))
                        .child(format!("Error: {error}")),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        div()
                            .id("rules")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.list_scroll)
                            .children(self.rules.iter().enumerate().map(|(i, domain)| {
                                div()
                                    .min_h(px(42.))
                                    .mb_1()
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .rounded_md()
                                    .hover(move |row| row.bg(rgba((p.control << 8) | 0x49)))
                                    .when_else(
                                        self.show_sites,
                                        |row| {
                                            let name = domain.clone();
                                            row.child(
                                                div().flex_1().truncate().child(domain.clone()),
                                            )
                                            .when(
                                                !matches!(self.state, State::Locked(_)),
                                                |row| {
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
                                                            .text_color(rgb(p.muted))
                                                            .hover(move |b| {
                                                                b.bg(rgb(p.line))
                                                                    .text_color(rgb(p.ink))
                                                            })
                                                            .child("×")
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    v.update_rule(&name, false, cx)
                                                                },
                                                            )),
                                                    )
                                                },
                                            )
                                        },
                                        |row| row.child(site_mask(p)),
                                    )
                            })),
                    )
                    .child(self.list_scrollbar(p)),
            )
    }
}
struct PopupSlide {
    hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
    distance: i32,
    closing: bool,
    task: Option<Task<()>>,
}

impl PopupSlide {
    fn open([x, y, w, h]: [i32; 4], window: &Window, cx: &Context<Panel>) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*};
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let hwnd = handle.hwnd.get() as _;
        let mut enabled = 0i32;
        unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            )
        };
        let distance = if enabled != 0 {
            (28 * unsafe { GetDpiForWindow(hwnd) } as i32 + 48) / 96
        } else {
            0
        };
        let mut slide = Self {
            hwnd,
            x,
            y,
            distance,
            closing: false,
            task: None,
        };
        unsafe {
            SetWindowPos(hwnd, HWND_TOP, x, y + distance, w, h, SWP_SHOWWINDOW);
            SetForegroundWindow(hwnd);
        }
        if distance > 0 {
            slide.animate(y + distance, y, window, cx);
        }
        Some(slide)
    }

    fn animate(&mut self, from: i32, to: i32, window: &Window, cx: &Context<Panel>) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let (hwnd, x, closing) = (self.hwnd, self.x, self.closing);
        self.task = Some(cx.spawn_in(window, async move |_, cx| {
            let start = Instant::now();
            let duration = if closing { 0.13 } else { 0.19 };
            loop {
                let t = (start.elapsed().as_secs_f32() / duration).min(1.);
                let eased = if closing {
                    t * t
                } else {
                    1. - (1. - t).powi(3)
                };
                let y = from + ((to - from) as f32 * eased).round() as i32;
                if cx
                    .update(|window, _| {
                        unsafe {
                            SetWindowPos(
                                hwnd,
                                std::ptr::null_mut(),
                                x,
                                y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                            )
                        };
                        if closing && t >= 1. {
                            window.remove_window();
                        }
                    })
                    .is_err()
                    || t >= 1.
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
            }
        }));
    }
}

impl Panel {
    fn dismiss_popup(&mut self, window: &mut Window, cx: &Context<Self>) {
        use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetWindowRect};
        let Some(slide) = &mut self.popup_slide else {
            window.remove_window();
            return;
        };
        if slide.closing {
            return;
        }
        slide.closing = true;
        let mut rect = RECT::default();
        if slide.distance == 0 || unsafe { GetWindowRect(slide.hwnd, &mut rect) } == 0 {
            window.remove_window();
        } else {
            slide.animate(rect.top, slide.y + slide.distance, window, cx);
        }
    }
}

fn apply_backdrop(window: &Window, popup: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMSBT_MAINWINDOW, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows_sys::Win32::UI::Controls::MARGINS;
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    let material = if popup {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_MAINWINDOW
    };
    let hwnd = handle.hwnd.get() as _;
    unsafe {
        if popup {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&DWMWCP_ROUND as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }
        let frame = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        if DwmExtendFrameIntoClientArea(hwnd, &frame) < 0 {
            return false;
        }
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&material as *const i32).cast(),
            size_of_val(&material) as u32,
        ) >= 0
    }
}

pub fn run(popup: Option<[i32; 4]>) {
    if popup.is_some() {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        // The taskbar supplies screen pixels, including on scaled displays.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }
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
                show: popup.is_none(),
                kind: if popup.is_some() {
                    WindowKind::PopUp
                } else {
                    WindowKind::Normal
                },
                window_min_size: popup.is_none().then(|| size(px(390.), px(320.))),
                is_movable: popup.is_none(),
                is_resizable: popup.is_none(),
                is_minimizable: popup.is_none(),
                titlebar: popup.is_none().then(|| TitlebarOptions {
                    title: Some("veto".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let panel = cx.new(|cx| {
                    let mut panel = Panel::new(cx);
                    panel.has_backdrop = apply_backdrop(window, popup.is_some());
                    if let Some(rect) = popup {
                        if panel.has_backdrop {
                            panel.glass = glass::backdrop(rect);
                        }
                        panel.popup_slide = PopupSlide::open(rect, window, cx);
                        cx.observe_window_activation(window, |view: &mut Panel, window, cx| {
                            if !window.is_window_active() && view.pending.is_none() {
                                view.dismiss_popup(window, cx);
                            }
                        })
                        .detach();
                    }
                    cx.observe_window_appearance(window, |_, _, cx| {
                        cx.notify();
                    })
                    .detach();
                    panel
                });
                let current = panel.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    let Some(panel) = current.upgrade() else {
                        return true;
                    };
                    panel.update(cx, |view, cx| {
                        if view.pending.is_some() {
                            return false;
                        }
                        if popup.is_some() {
                            view.dismiss_popup(window, cx);
                            false
                        } else {
                            true
                        }
                    })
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
