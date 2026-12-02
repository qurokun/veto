mod glass;
use gpui::{prelude::*, *};
use std::{
    cell::Cell,
    collections::BTreeSet,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use veto::{
    lifecycle::{self, State},
    policy::site_domain,
};

#[derive(Clone, Copy)]
struct Palette {
    light: bool,
    ink: u32,
    muted: u32,
    line: u32,
    control: u32,
    card: u32,
    backdrop_tint: u32,

    inverse: u32,
    primary_glass: GlassFinish,
    secondary_glass: GlassFinish,
    selection: u32,
}

impl Palette {
    fn for_window(appearance: WindowAppearance) -> Self {
        if matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                light: false,
                ink: 0xf2f2f2,
                muted: 0xbdbdbd,
                line: 0x515151,
                control: 0x373737,
                card: 0x303030,
                backdrop_tint: 0x131519c2,

                inverse: 0x181818,
                primary_glass: GlassFinish {
                    top: 0xf0f5fbd4,
                    bottom: 0xe1e8f0c9,
                    edge: 0xffffff22,
                },
                secondary_glass: GlassFinish {
                    top: 0xf3f8ff1e,
                    bottom: 0xebf3fc12,
                    edge: 0xf3f8ff27,
                },
                selection: 0x595959,
            }
        } else {
            Self {
                light: true,
                ink: 0x171717,
                muted: 0x606060,
                line: 0xd6d6d6,
                control: 0xffffff,
                card: 0xf7f7f7,
                backdrop_tint: 0xf8f9fbd2,

                inverse: 0xffffff,
                primary_glass: GlassFinish {
                    top: 0x24303cd6,
                    bottom: 0x212c37db,
                    edge: 0xffffff14,
                },
                secondary_glass: GlassFinish {
                    top: 0xffffff50,
                    bottom: 0xffffff39,
                    edge: 0xffffff20,
                },
                selection: 0xd4d4d4,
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
const START_DELAY: Duration = Duration::from_secs(3);

struct Countdown {
    started: Instant,
    _task: Task<()>,
}

impl Countdown {
    fn seconds_left(&self) -> u64 {
        START_DELAY
            .as_secs()
            .saturating_sub(self.started.elapsed().as_secs())
            .max(1)
    }

    fn outline(&self, window: &Window, motion: bool, ink: u32) -> impl IntoElement + use<> {
        let elapsed = self.started.elapsed();
        let progress = if motion {
            if elapsed < START_DELAY {
                window.request_animation_frame();
            }
            elapsed.as_secs_f32() / START_DELAY.as_secs_f32()
        } else {
            elapsed.as_secs() as f32 / START_DELAY.as_secs_f32()
        };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                use std::f32::consts::PI;
                let center = bounds.center();
                let radius = bounds.size.height / 2. - px(1.5);
                let straight = bounds.size.width - bounds.size.height;
                if radius <= px(0.) || straight <= px(0.) {
                    return;
                }
                let arc = radius * PI;
                let mut left = (straight + arc) * (2. * progress.clamp(0., 1.));
                let mut path = PathBuilder::stroke(px(1.6));
                path.move_to(center + point(px(0.), -radius));
                for (part, length) in [straight / 2., arc, straight, arc, straight / 2.]
                    .into_iter()
                    .enumerate()
                {
                    if left <= px(0.) {
                        break;
                    }
                    let distance = left.min(length);
                    let end = match part {
                        0 => point(distance, -radius),
                        2 => point(straight / 2. - distance, radius),
                        4 => point(distance - straight / 2., -radius),
                        _ => {
                            let side = if part == 1 { 1. } else { -1. };
                            let angle = PI * (distance / length);
                            point(
                                (straight / 2. + radius * angle.sin()) * side,
                                -radius * angle.cos() * side,
                            )
                        }
                    };
                    if part == 1 || part == 3 {
                        path.arc_to(point(radius, radius), px(0.), false, true, center + end);
                    } else {
                        path.line_to(center + end);
                    }
                    left -= distance;
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgba((ink << 8) | 0xd0));
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SessionOperation {
    Start,
    Stop,
    Restore,
}

impl SessionOperation {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "Starting…",
            Self::Stop => "Stopping…",
            Self::Restore => "Restoring…",
        }
    }
}

struct Panel {
    shields: Arc<Image>,
    glass: Option<Rc<glass::Backdrop>>,
    has_backdrop: bool,
    awaiting_request: bool,
    list_scroll: ScrollHandle,
    thumb_grab: Rc<Cell<Option<Pixels>>>,
    popup: Option<Popup>,
    window_height_reduction: Option<Pixels>,
    input: DomainField,
    focus: FocusHandle,
    caret_visible: bool,
    caret_blink: Option<Task<()>>,
    duration: LockDuration,
    motion: bool,
    duration_reveal: Transition,
    editing_duration: bool,
    picker: Option<Unit>,
    picker_focus: FocusHandle,
    rules: BTreeSet<String>,
    show_sites: bool,
    state: State,
    countdown: Option<Countdown>,
    pending: Option<SessionOperation>,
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
                    if state != self.state {
                        self.countdown = None;
                        self.editing_duration = false;
                        self.picker = None;
                    }
                    self.show_sites &= !rules.is_empty();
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
    fn new(awaiting_request: bool, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            shields: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../taskbar/shields.png").to_vec(),
            )),
            glass: None,
            has_backdrop: false,
            awaiting_request,
            list_scroll: ScrollHandle::new(),
            thumb_grab: Rc::default(),
            popup: None,
            window_height_reduction: None,
            input: DomainField::default(),
            focus: cx.focus_handle(),
            caret_visible: false,
            caret_blink: None,
            duration: LockDuration::default(),
            motion: animations_enabled(),
            duration_reveal: Transition::new(0.),
            editing_duration: false,
            picker: None,
            picker_focus: cx.focus_handle(),
            rules: BTreeSet::new(),
            show_sites: false,
            state: State::Stopped,
            countdown: None,
            pending: None,
            error: None,
        };
        panel.refresh(cx);
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if view
                    .update(cx, |view, cx| {
                        if !view.awaiting_request && view.pending.is_none() {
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
    fn change_session(&mut self, cx: &mut Context<Self>) {
        if !self.can_change_session() {
            return;
        }
        if self.countdown.is_some() {
            self.countdown = None;
            cx.notify();
            return;
        }
        let minutes = self.duration.total();
        self.editing_duration = false;
        self.picker = None;
        self.error = None;
        if self.state == State::Stopped {
            let started = Instant::now();
            let task = cx.spawn(async move |view, cx| {
                for tick in 1..=START_DELAY.as_secs() {
                    let remaining = Duration::from_secs(tick).saturating_sub(started.elapsed());
                    cx.background_executor().timer(remaining).await;
                    if view
                        .update(cx, |view, cx| {
                            if tick == START_DELAY.as_secs() && view.countdown.take().is_some() {
                                view.run_session(true, minutes, cx);
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.countdown = Some(Countdown {
                started,
                _task: task,
            });
            cx.notify();
        } else {
            self.run_session(false, minutes, cx);
        }
    }
    fn run_session(&mut self, start: bool, minutes: u32, cx: &mut Context<Self>) {
        self.pending = Some(match (start, self.state) {
            (true, _) => SessionOperation::Start,
            (false, State::Incomplete) => SessionOperation::Restore,
            (false, _) => SessionOperation::Stop,
        });
        cx.notify();
        let operation = cx.background_executor().spawn(async move {
            if start {
                lifecycle::start(minutes)
            } else {
                lifecycle::stop()
            }
        });
        cx.spawn(async move |view, cx| {
            let result = operation.await;
            let _ = view.update(cx, |view, cx| {
                view.pending = None;
                view.error = result.err().map(|error| format!("{error:#}"));
                view.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn reset_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.caret_blink = None;
        self.caret_visible = self.focus.is_focused(window) && window.is_window_active();
        if self.caret_visible {
            let millis =
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
            if millis != 0 && millis != u32::MAX {
                self.caret_blink = Some(cx.spawn(async move |view, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(millis.into()))
                            .await;
                        if view
                            .update(cx, |view, cx| {
                                view.caret_visible = !view.caret_visible;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            }
        }
        cx.notify();
    }
    fn edit(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
        self.reset_caret(window, cx);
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(r) = range.or(self.input.marked.take()) {
            self.input.anchor = r.start.min(self.input.text.len());
            self.input.cursor = r.end.min(self.input.text.len());
        }
        if !self.input.replace(text) {
            self.error = Some("Enter an ASCII domain name or paste a URL.".into());
        }
        self.reset_caret(window, cx);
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
#[derive(Clone, Copy)]
struct GlassFinish {
    top: u32,
    bottom: u32,
    edge: u32,
}

impl GlassFinish {
    fn surface(self, opacity_boost: u8) -> Background {
        let tint = |value: u32| {
            rgba((value & 0xffffff00) | u32::from((value as u8).saturating_add(opacity_boost)))
        };
        linear_gradient(
            158.,
            linear_color_stop(tint(self.top), 0.),
            linear_color_stop(tint(self.bottom), 1.),
        )
    }
}

const SESSION_CONTROL_HEIGHT: f32 = 30.;
const WINDOW_MIN_HEIGHT: f32 = 300.;

fn session_row_height(window: &Window) -> Pixels {
    // py_1 on both sides of the controls, plus one gap_3 between rows.
    px(SESSION_CONTROL_HEIGHT) + window.rem_size() * 1.25
}

fn animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut enabled = 0i32;
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) };
    enabled != 0
}

#[derive(Clone, Copy)]
struct Transition {
    from: f32,
    to: f32,
    started: Instant,
}

impl Transition {
    fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: Instant::now(),
        }
    }
    fn value(&self) -> f32 {
        let t = (self.started.elapsed().as_secs_f32() / 0.16).min(1.);
        self.from + (self.to - self.from) * t * t * (3. - 2. * t)
    }
    fn retarget(&mut self, to: f32, motion: bool) {
        if self.to != to {
            self.from = if motion { self.value() } else { to };
            self.to = to;
            self.started = Instant::now();
        }
    }
    fn frame(&self, window: &Window) -> f32 {
        if self.from != self.to && self.started.elapsed() < Duration::from_millis(160) {
            window.request_animation_frame();
        }
        self.value()
    }
}
struct AnimatedCaption {
    text: SharedString,
    previous: Option<SharedString>,
    changed: Instant,
}

fn animated_text(
    id: &'static str,
    label: impl Into<SharedString>,
    motion: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let label = label.into();
    let caption = window.use_keyed_state((id, 0usize), cx, |_, _| AnimatedCaption {
        text: label.clone(),
        previous: None,
        changed: Instant::now(),
    });
    if caption.read(cx).text != label {
        caption.update(cx, |c, _| {
            c.previous = motion.then(|| c.text.clone());
            c.text = label.clone();
            c.changed = Instant::now();
        });
    }
    let caption = caption.read(cx);
    let progress = (caption.changed.elapsed().as_secs_f32() / 0.16).min(1.);
    let outgoing = caption
        .previous
        .as_ref()
        .filter(|_| motion && progress < 1.);
    let blend = if outgoing.is_some() {
        window.request_animation_frame();
        progress * progress * (3. - 2. * progress)
    } else {
        1.
    };
    let outgoing = outgoing.cloned();
    div()
        .relative()
        .overflow_hidden()
        .when_some(outgoing, |wrap, text| {
            wrap.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(-4. * blend))
                    .whitespace_nowrap()
                    .opacity(1. - blend)
                    .child(text),
            )
        })
        .child(
            div()
                .relative()
                .top(px(4. * (1. - blend)))
                .opacity(blend)
                .child(label),
        )
}
fn button(
    p: Palette,
    id: &'static str,
    label: &'static str,
    countdown: Option<&Countdown>,
    primary: bool,
    window: &mut Window,
    cx: &mut Context<Panel>,
    motion: bool,
) -> Stateful<Div> {
    let glass = if primary {
        p.primary_glass
    } else {
        p.secondary_glass
    };
    let state = window.use_keyed_state(id, cx, |_, _| Transition::new(0.));
    let strength = state.read(cx).frame(window);
    let change = move |value: f32, cx: &mut App| {
        state.update(cx, |t, cx| {
            t.retarget(value, motion);
            cx.notify();
        })
    };
    div()
        .id(id)
        .px_4()
        .h(px(SESSION_CONTROL_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .relative()
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .bg(glass.surface(0))
        .border_color(rgba(glass.edge))
        .text_color(rgb(if primary { p.inverse } else { p.ink }))
        .on_hover({
            let change = change.clone();
            move |over, _, cx| change(if *over { 0.55 } else { 0. }, cx)
        })
        .on_mouse_down(MouseButton::Left, {
            let change = change.clone();
            move |_, _, cx| change(1., cx)
        })
        .on_mouse_up(MouseButton::Left, {
            let change = change.clone();
            move |_, _, cx| change(0.55, cx)
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| change(0., cx))
        .when(strength > 0.001, |b| {
            b.child(div().absolute().inset_0().rounded_full().bg(rgba(
                (if p.light && !primary {
                    0x19334b00
                } else {
                    0xffffff00
                }) | (strength * 56.) as u32,
            )))
        })
        .when_some(countdown, |b, count| {
            b.child(count.outline(window, motion, if primary { p.inverse } else { p.ink }))
                .tooltip(|_, cx| cx.new(|_| VisibilityHint("Cancel countdown")).into())
        })
        .child(match countdown {
            Some(count) => div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(animated_text(
                    "countdown-seconds",
                    format!("{}s", count.seconds_left()),
                    motion,
                    window,
                    cx,
                ))
                .child(div().text_base().font_weight(FontWeight::NORMAL).child("×")),
            None => animated_text(id, label, motion, window, cx),
        })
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

fn step_chevron(up: bool, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let (end, tip) = if up { (4.5, 1.5) } else { (1.5, 4.5) };
            let mut line = PathBuilder::stroke(px(1.2));
            line.move_to(b.origin + point(px(1.), px(end)));
            line.line_to(b.origin + point(px(4.), px(tip)));
            line.line_to(b.origin + point(px(7.), px(end)));
            if let Ok(path) = line.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w(px(8.))
    .h(px(6.))
}
impl Panel {
    fn duration_control(
        &self,
        p: Palette,
        unit: Unit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = self.duration.value(unit);
        let label = unit.label();
        let open = self.picker == Some(unit) && self.pending.is_none();
        div()
            .relative()
            .flex()
            .items_center()
            .rounded(px(7.))
            .when(open, |d| d.bg(p.secondary_glass.surface(14)))
            .child(
                div()
                    .id(("duration-value", unit as usize))
                    .cursor_pointer()
                    .px_2()
                    .py(px(3.))
                    .text_sm()
                    .child(animated_text(
                        label,
                        format!("{value:02} {label}"),
                        self.motion,
                        window,
                        cx,
                    ))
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
                    .children([true, false].into_iter().map(|up| {
                        let enabled = !up || self.duration.hours < Unit::Hours.max();
                        div()
                            .id((label, usize::from(up)))
                            .w(px(22.))
                            .h(px(15.))
                            .flex()
                            .justify_center()
                            .items_center()
                            .text_xs()
                            .child(step_chevron(up, if enabled { p.ink } else { p.muted }))
                            .when(!enabled, |b| b.text_color(rgb(p.muted)))
                            .when(enabled, |b| {
                                b.cursor_pointer()
                                    .hover(move |b| b.bg(p.secondary_glass.surface(16)))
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
                                    |b| b.bg(p.primary_glass.surface(0)).text_color(rgb(p.inverse)),
                                    |b| b.hover(move |b| b.bg(p.secondary_glass.surface(16))),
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
    fn domain_input(&self, window: &Window, focused: bool, cx: &Context<Self>) -> Stateful<Div> {
        let p = Palette::for_window(window.appearance());
        let field = &self.input;
        let focus = &self.focus;
        let r = field.range();
        let t = &field.text;
        let caret = || {
            div()
                .w(px(1.))
                .h(px(17.))
                .flex_none()
                .when(self.caret_visible, |d| d.bg(rgb(p.ink)))
        };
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
            .h(px(32.))
            .px_3()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, w, cx| {
                    click_focus.focus(w);
                    view.reset_caret(w, cx);
                }),
            )
            .on_mouse_down_out(cx.listener(|view, _, window, _| {
                if view.focus.is_focused(window) {
                    window.blur();
                }
            }))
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
        let status_text: String = if self.countdown.is_some() {
            if self.state == State::Running {
                "Waiting to lock".into()
            } else {
                "Preparing to block".into()
            }
        } else if let Some(op) = self.pending {
            op.label().into()
        } else {
            match self.state {
                State::Locked(mins) => format!("Locked · {mins} min left"),
                _ => status.to_string(),
            }
        };
        let blocking = matches!(self.state, State::Running | State::Locked(_));
        let locked = matches!(self.state, State::Locked(_));
        let expanded = (self.show_sites && !self.rules.is_empty()) || self.error.is_some();
        if let Some(slide) = &mut self.popup {
            slide.resize_to_content(expanded, locked, window, cx);
        } else if !window.is_maximized()
            && !window.is_fullscreen()
            && locked != self.window_height_reduction.is_some()
        {
            let mut size = window.viewport_size();
            let adjustment = if locked {
                let reduction = session_row_height(window)
                    .min((size.height - px(WINDOW_MIN_HEIGHT)).max(px(0.)));
                self.window_height_reduction = Some(reduction);
                -reduction
            } else {
                self.window_height_reduction.take().unwrap_or_default()
            };
            if adjustment != px(0.) {
                size.height += adjustment;
                window.resize(size);
            }
        }
        let input_focused = self.focus.is_focused(window) && window.is_window_active();
        let input = self.domain_input(window, input_focused, cx);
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
                        img(lens.face.clone())
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .w_full()
                            .h(px(lens.height as f32 / window.scale_factor()))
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
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child({
                                // The taskbar sprite has two square tiles: stopped, then blocking.
                                let tile = px(30.);
                                div()
                                    .relative()
                                    .size(tile)
                                    .flex_none()
                                    .overflow_hidden()
                                    .child(
                                        img(self.shields.clone())
                                            .absolute()
                                            .top_0()
                                            .left(if blocking { -tile } else { px(0.) })
                                            .w(tile * 2.)
                                            .h(tile),
                                    )
                            })
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("veto"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(rgb(if blocking { p.ink } else { p.muted }))
                            .child(div().size(px(6.)).flex_none().rounded_full().when_else(
                                blocking,
                                |dot| dot.bg(rgb(if p.light { 0x24845f } else { 0x79cba2 })),
                                |dot| dot.border_1().border_color(rgb(p.muted)),
                            ))
                            .child(animated_text(
                                "session-status",
                                status_text,
                                self.motion,
                                window,
                                cx,
                            )),
                    ),
            )
            .when(!locked, |panel| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .flex_wrap()
                        .when(
                            matches!(self.state, State::Stopped | State::Running),
                            |row| {
                                let total = self.duration.total();
                                let caption = match (total / 60, total % 60) {
                                    (0, 0) => "No time limit".into(),
                                    (0, m) => format!("{m} min"),
                                    (h, 0) => format!("{h} h"),
                                    (h, m) => format!("{h} h {m} min"),
                                };
                                let enabled = self.state == State::Stopped
                                    && self.countdown.is_none()
                                    && self.pending.is_none();
                                let edit = enabled && self.editing_duration;
                                self.duration_reveal
                                    .retarget(if edit { 1. } else { 0. }, self.motion);
                                let reveal = self.duration_reveal.frame(window);
                                let selector = div()
                                    .w(px(116. + 60. * reveal))
                                    .h(px(SESSION_CONTROL_HEIGHT))
                                    .justify_between()
                                    .when(reveal > 0. && reveal < 1., |d| d.overflow_hidden())
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .bg(p.secondary_glass.surface(12))
                                    .when(!enabled, |chip| chip.opacity(0.55))
                                    .when_some(self.glass.clone(), |chip, lens| {
                                        chip.child(
                                            canvas(
                                                |_, _, _| (),
                                                move |bounds, _, window, _| {
                                                    lens.paint_control(bounds, window)
                                                },
                                            )
                                            .absolute()
                                            .inset_0(),
                                        )
                                    })
                                    .when(edit, |chip| {
                                        chip.pl_2()
                                            .child(self.duration_control(
                                                p,
                                                Unit::Hours,
                                                window,
                                                cx,
                                            ))
                                            .child(self.duration_control(
                                                p,
                                                Unit::Minutes,
                                                window,
                                                cx,
                                            ))
                                    })
                                    .child(
                                        div()
                                            .id("duration-disclosure")
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .px_3()
                                            .h(px(SESSION_CONTROL_HEIGHT))
                                            .flex_1()
                                            .justify_between()
                                            .rounded_full()
                                            .text_sm()
                                            .when(!edit, |button| {
                                                button.child(animated_text(
                                                    "duration-caption",
                                                    caption,
                                                    self.motion,
                                                    window,
                                                    cx,
                                                ))
                                            })
                                            .child(step_chevron(edit, p.ink))
                                            .when(enabled, |button| {
                                                button.cursor_pointer().on_click(cx.listener(
                                                    |view, _, _, cx| {
                                                        view.editing_duration =
                                                            !view.editing_duration;
                                                        view.picker = None;
                                                        cx.notify();
                                                    },
                                                ))
                                            }),
                                    );
                                row.child(selector)
                            },
                        )
                        .child(
                            button(
                                p,
                                "toggle",
                                self.pending.map_or(action, SessionOperation::label),
                                self.countdown.as_ref(),
                                true,
                                window,
                                cx,
                                self.motion,
                            )
                            .px_2()
                            .when(self.state != State::Incomplete, |b| b.px(px(4.)).w(px(66.)))
                            .when(self.can_change_session(), |b| {
                                b.on_click(cx.listener(|v, _, _, cx| v.change_session(cx)))
                            }),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_2()
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(
                        animated_text(
                            "site-count",
                            format!("Blocked sites ({})", self.rules.len()),
                            self.motion,
                            window,
                            cx,
                        ),
                    ))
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
                                .hover(move |b| b.bg(p.secondary_glass.surface(16)))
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pr(px(3.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgba(if input_focused {
                        0
                    } else {
                        p.secondary_glass.edge
                    }))
                    .bg(p.secondary_glass.surface(0))
                    .child(input)
                    .child(
                        button(p, "add", "Add", None, false, window, cx, self.motion)
                            .h(px(25.))
                            .py_0()
                            .flex()
                            .items_center()
                            .px_3()
                            .rounded(px(7.))
                            .bg(rgba(0))
                            .border_0()
                            .on_click(cx.listener(|v, _, _, cx| {
                                let name = v.input.text.clone();
                                v.update_rule(&name, true, cx);
                            })),
                    )
                    .when(input_focused, |row| {
                        row.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    // Keep the focus stroke on whole device pixels at fractional DPI.
                                    let scale = window.scale_factor();
                                    let align =
                                        |v: Pixels| px((f32::from(v) * scale).round() / scale);
                                    let start = point(align(bounds.left()), align(bounds.top()));
                                    let end = point(align(bounds.right()), align(bounds.bottom()));
                                    let stroke = px((1.5 * scale).round() / scale);
                                    window.paint_quad(
                                        outline(
                                            Bounds::from_corners(start, end),
                                            rgba(if p.light { 0x394e63bd } else { 0xd1e6f6ae }),
                                            BorderStyle::Solid,
                                        )
                                        .corner_radii(px(10.))
                                        .border_widths(stroke),
                                    );
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                    }),
            )
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.ink))
                        .child(format!("Error: {error}")),
                )
            })
            .when(self.show_sites, |panel| {
                panel.child(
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
                                    let name = domain.clone();
                                    div()
                                        .min_h(px(39.))
                                        .mb_1()
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .rounded_md()
                                        .hover(move |row| row.bg(rgba((p.control << 8) | 0x49)))
                                        .child(div().flex_1().truncate().child(domain.clone()))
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
                                                    .text_color(rgb(p.muted))
                                                    .hover(move |b| {
                                                        b.bg(p.secondary_glass.surface(16))
                                                            .text_color(rgb(p.ink))
                                                    })
                                                    .child("×")
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        v.update_rule(&name, false, cx)
                                                    })),
                                            )
                                        })
                                })),
                        )
                        .child(self.list_scrollbar(p)),
                )
            })
    }
}
fn set_opacity(hwnd: windows_sys::Win32::Foundation::HWND, alpha: u8) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style & WS_EX_LAYERED as isize == 0 {
            if alpha == 255 {
                return;
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
        }
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        if alpha == 255 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED as isize));
        }
    }
}

struct Popup {
    hwnd: windows_sys::Win32::Foundation::HWND,
    full: [i32; 4],
    target_height: i32,
    motion: bool,
    alpha: u8,
    fade: Option<Task<()>>,
    closing: bool,
    task: Option<Task<()>>,
}

impl Popup {
    fn height(available: i32, expanded: bool, locked: bool, scale: f32, window: &Window) -> i32 {
        let trim = if locked {
            f32::from(session_row_height(window)) * scale
        } else {
            0.
        };
        let compact = ((228. * scale - trim).round() as i32).clamp(1, available);
        if expanded {
            (available - trim.round() as i32).max(compact)
        } else {
            compact
        }
    }

    fn open(
        [x, y, w, h]: [i32; 4],
        anchor: Option<usize>,
        locked: bool,
        window: &Window,
        cx: &Context<Panel>,
    ) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*};
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let hwnd = handle.hwnd.get() as _;
        let motion = animations_enabled();
        let full = [x, y, w, h];
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.;
        let target_height = Self::height(h, false, locked, scale, window);
        let y = y + h - target_height;
        let h = target_height;
        let mut slide = Self {
            full,
            target_height,
            hwnd,
            motion,
            alpha: if motion { 1 } else { 255 },
            fade: None,
            closing: false,
            task: None,
        };
        // Resizing sends WM_SIZE synchronously. Let GPUI finish creating the
        // window first so its initial layout uses the actual client area.
        slide.task = Some(cx.spawn_in(window, async move |view, cx| {
            if motion {
                set_opacity(hwnd, 1);
            }
            unsafe {
                SetWindowPos(
                    hwnd,
                    popup_z_order(anchor),
                    x,
                    y,
                    w,
                    h,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
                if anchor.is_none() {
                    SetForegroundWindow(hwnd);
                }
            }
            if motion {
                let _ = view.update_in(cx, |panel, window, cx| {
                    if let Some(slide) = &mut panel.popup {
                        slide.animate(window, cx, None);
                    }
                });
            }
        }));
        if let Some(anchor) = anchor {
            cx.spawn_in(window, async move |view, cx| {
                let mut outside = None;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                    if view
                        .update_in(cx, |panel, window, cx| {
                            if panel.pending.is_some()
                                || panel.countdown.is_some()
                                || popup_hovered(hwnd, anchor, y + h)
                            {
                                outside = None;
                            } else if outside.get_or_insert_with(Instant::now).elapsed()
                                >= leave_delay(anchor as _, y + h)
                            {
                                panel.dismiss_popup(window, cx, Some(anchor));
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        Some(slide)
    }

    fn resize_to_content(
        &mut self,
        expanded: bool,
        locked: bool,
        window: &Window,
        cx: &Context<Panel>,
    ) {
        use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::*};
        let [x, y, width, full_height] = self.full;
        let target = Self::height(full_height, expanded, locked, window.scale_factor(), window);
        if self.target_height == target || self.closing {
            return;
        }
        let hwnd = self.hwnd;
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return;
        }
        let bottom = y + full_height;
        let from = rect.bottom - rect.top;
        let motion = self.motion && from != target;
        self.target_height = target;
        // SetWindowPos delivers resize messages synchronously. Run it between
        // GPUI updates so the resize callback can update the viewport and layout.
        self.task = Some(cx.spawn_in(window, async move |_, cx| {
            let start = Instant::now();
            let seconds = if target > from { 0.20 } else { 0.16 };
            let mut last = None;
            loop {
                let t = if motion {
                    (start.elapsed().as_secs_f32() / seconds).min(1.)
                } else {
                    1.
                };
                let progress = t * t * (3. - 2. * t);
                let height = from + ((target - from) as f32 * progress).round() as i32;
                if last != Some(height) {
                    let ok = unsafe {
                        SetWindowPos(
                            hwnd,
                            std::ptr::null_mut(),
                            x,
                            bottom - height,
                            width,
                            height,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        )
                    };
                    if ok == 0 {
                        break;
                    }
                    last = Some(height);
                }
                if t >= 1. {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
            }
        }));
    }
    fn animate(&mut self, window: &Window, cx: &Context<Panel>, hover_close: Option<usize>) {
        let (hwnd, closing) = (self.hwnd, self.closing);
        let from = self.alpha as f32;
        let to = if closing { 0. } else { 255. };
        let bottom = self.full[1] + self.full[3];
        self.fade = Some(cx.spawn_in(window, async move |view, cx| {
            let start = Instant::now();
            let duration = if closing { 0.05 } else { 0.08 };
            loop {
                if hover_close.is_some_and(|anchor| popup_hovered(hwnd, anchor, bottom)) {
                    let _ = view.update_in(cx, |panel, window, cx| {
                        if let Some(slide) = &mut panel.popup {
                            slide.closing = false;
                            slide.animate(window, cx, None);
                        }
                    });
                    break;
                }
                let t = (start.elapsed().as_secs_f32() / duration).min(1.);
                let eased = if closing {
                    t * t
                } else {
                    1. - (1. - t).powi(3)
                };
                let alpha = (from + (to - from) * eased).round() as u8;
                if view
                    .update_in(cx, |panel, window, _| {
                        if let Some(popup) = &mut panel.popup {
                            set_opacity(hwnd, alpha);
                            popup.alpha = alpha;
                        }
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
    fn dismiss_popup(
        &mut self,
        window: &mut Window,
        cx: &Context<Self>,
        hover_close: Option<usize>,
    ) {
        let Some(slide) = &mut self.popup else {
            window.remove_window();
            return;
        };
        if slide.closing {
            return;
        }
        slide.closing = true;
        if !slide.motion {
            window.remove_window();
        } else {
            slide.animate(window, cx, hover_close);
        }
    }
}

fn leave_delay(anchor: windows_sys::Win32::Foundation::HWND, panel_bottom: i32) -> Duration {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    };
    let mut badge = RECT::default();
    let mut pointer = POINT::default();
    unsafe {
        let inset = (8 * GetDpiForWindow(anchor).max(96) / 96) as i32;
        if GetWindowRect(anchor, &mut badge) != 0
            && GetCursorPos(&mut pointer) != 0
            && pointer.x >= badge.left - inset
            && pointer.x < badge.right + inset
            && pointer.y >= panel_bottom - inset
            && pointer.y < badge.top + inset
        {
            return Duration::from_millis(200);
        }
    }
    Duration::from_millis(20)
}

fn popup_hovered(hwnd: windows_sys::Win32::Foundation::HWND, anchor: usize, bottom: i32) -> bool {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
    let badge = anchor as windows_sys::Win32::Foundation::HWND;
    unsafe {
        let mut pos = POINT::default();
        if GetCursorPos(&mut pos) == 0 {
            return false;
        }
        let under = WindowFromPoint(pos);
        if under == badge || IsChild(badge, under) != 0 {
            return true;
        }
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(
            GetWindowThreadProcessId(hwnd, std::ptr::null_mut()),
            &mut gui,
        ) != 0
            && (!gui.hwndCapture.is_null() || !gui.hwndMenuOwner.is_null())
        {
            return true;
        }
        if GetGUIThreadInfo(
            GetWindowThreadProcessId(badge, std::ptr::null_mut()),
            &mut gui,
        ) != 0
            && gui.hwndMenuOwner == badge
        {
            return true;
        }
        pos.y < bottom && GetAncestor(under, GA_ROOTOWNER) == hwnd
    }
}

fn popup_z_order(anchor: Option<usize>) -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::{
        Win32::{System::Registry::*, UI::WindowsAndMessaging::*},
        w,
    };
    let Some(anchor) = anchor else {
        return HWND_TOPMOST;
    };
    unsafe {
        let bar = GetAncestor(anchor as _, GA_PARENT);
        let mut light = 1u32;
        let mut bytes = size_of_val(&light) as u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut light).cast(),
            &mut bytes,
        );
        // Place the flyout behind the dark taskbar so its shadow misses the badge.
        if light == 0
            && !bar.is_null()
            && GetWindowLongPtrW(bar, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0
        {
            bar
        } else {
            HWND_TOPMOST
        }
    }
}

fn prepare_window(window: &Window, popup: bool, anchor: Option<usize>) {
    use windows_sys::Win32::Graphics::Dwm::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let Some(hwnd) = native_window(window) else {
        return;
    };
    if popup {
        unsafe {
            let disable = 1i32;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const disable).cast(),
                size_of_val(&disable) as u32,
            );
            let corner = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corner).cast(),
                size_of_val(&corner) as u32,
            );
        }
    }
    window.on_next_frame(move |_, _| unsafe {
        SetWindowPos(
            hwnd,
            popup_z_order(anchor),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    });
}

fn native_window(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    Some(handle.hwnd.get() as _)
}

fn apply_backdrop(window: &Window, popup: bool) -> bool {
    use windows_sys::Win32::{Graphics::Dwm::*, UI::Controls::MARGINS};
    let Some(hwnd) = native_window(window) else {
        return false;
    };
    let material = if popup {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_MAINWINDOW
    };
    let frame = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &frame) >= 0
            && DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&raw const material).cast(),
                size_of_val(&material) as u32,
            ) >= 0
    }
}

impl Panel {
    fn show_popup(
        &mut self,
        rect: [i32; 4],
        anchor: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.has_backdrop = true;
        // Acrylic can show a gray surface until the first GPU frame arrives.
        let panel_view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = panel_view.update(cx, |_, cx| {
                cx.spawn_in(window, async |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(190))
                        .await;
                    let _ = view.update_in(cx, |panel, window, cx| {
                        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
                        panel.has_backdrop = apply_backdrop(window, true);
                        if !panel.has_backdrop {
                            panel.glass = None;
                        }
                        cx.notify();
                    });
                })
                .detach();
            });
        });
        self.popup = Popup::open(
            rect,
            anchor,
            matches!(self.state, State::Locked(_)),
            window,
            cx,
        );
    }
}

pub fn run(popup: Option<[i32; 4]>, anchor: Option<usize>) {
    let is_popup = popup.is_some() || anchor.is_some();
    if is_popup {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        // The taskbar supplies screen pixels, including on scaled displays.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }
    // Sample the desktop in parallel with graphics initialization, before the window is shown.
    let glass = popup.and_then(|rect| {
        std::thread::Builder::new()
            .spawn(move || {
                use windows_sys::Win32::UI::HiDpi::*;
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
                glass::backdrop(rect)
            })
            .ok()
    });
    Application::new().run(move |cx| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(432.), px(468.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: if is_popup {
                    WindowBackgroundAppearance::Transparent
                } else {
                    Default::default()
                },
                show: !is_popup,
                focus: anchor.is_none(),
                kind: if is_popup {
                    WindowKind::PopUp
                } else {
                    WindowKind::Normal
                },
                window_min_size: (!is_popup).then(|| size(px(366.), px(WINDOW_MIN_HEIGHT))),
                is_movable: !is_popup,
                is_resizable: !is_popup,
                is_minimizable: !is_popup,
                titlebar: (!is_popup).then(|| TitlebarOptions {
                    title: Some("veto".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.set_rem_size(px(15.));
                let panel = cx.new(|cx| {
                    let mut panel = Panel::new(popup.is_none() && anchor.is_some(), cx);
                    cx.on_focus(&panel.focus, window, Panel::reset_caret)
                        .detach();
                    cx.on_blur(&panel.focus, window, Panel::reset_caret)
                        .detach();
                    cx.observe_window_activation(window, Panel::reset_caret)
                        .detach();
                    prepare_window(window, is_popup, anchor);
                    if let Some(rect) = popup {
                        panel.glass = glass
                            .and_then(|task| task.join().ok().flatten())
                            .map(Rc::new);
                        panel.show_popup(rect, anchor, window, cx);
                    } else if anchor.is_some() {
                        cx.spawn_in(window, async move |view, cx| {
                            let request = cx
                                .background_executor()
                                .spawn(async move {
                                    use std::io::Read;
                                    use windows_sys::Win32::UI::HiDpi::*;
                                    let mut bytes = [0u8; 16];
                                    std::io::stdin().read_exact(&mut bytes).ok()?;
                                    let rect: [i32; 4] = std::array::from_fn(|i| {
                                        i32::from_le_bytes(
                                            bytes[i * 4..i * 4 + 4].try_into().unwrap(),
                                        )
                                    });
                                    if rect[2] <= 0 || rect[3] <= 0 {
                                        return None;
                                    }
                                    let previous = unsafe {
                                        SetThreadDpiAwarenessContext(
                                            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                                        )
                                    };
                                    let glass = glass::backdrop(rect);
                                    unsafe { SetThreadDpiAwarenessContext(previous) };
                                    Some((rect, glass))
                                })
                                .await;
                            let _ = view.update_in(cx, |panel, window, cx| {
                                if let Some((rect, glass)) = request {
                                    panel.awaiting_request = false;
                                    panel.glass = glass.map(Rc::new);
                                    panel.refresh(cx);
                                    panel.show_popup(rect, anchor, window, cx);
                                    cx.notify();
                                } else {
                                    window.remove_window();
                                }
                            });
                        })
                        .detach();
                    } else {
                        panel.has_backdrop = apply_backdrop(window, false);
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
                        view.countdown = None;
                        if is_popup {
                            view.dismiss_popup(window, cx, None);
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
        if anchor.is_none() {
            cx.activate(true);
        }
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
