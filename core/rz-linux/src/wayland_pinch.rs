//! winit 0.30 forwards touchscreen events on Linux but no touchpad pinch.
//! Listen on the app window's own Wayland connection, on the UI thread.
use crate::viewport::Viewport;
use eframe::egui::{Context, Pos2, Rect, Vec2, vec2};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::{sync::Arc, time::Duration};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::Backend,
    delegate_noop,
    protocol::{wl_pointer, wl_registry, wl_seat},
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1 as pinch, zwp_pointer_gestures_v1 as gestures,
};

pub enum Event {
    Begin,
    Update(f32, Vec2),
    End(bool),
}

#[derive(Default)]
pub struct Gesture {
    start: Option<(Viewport, Pos2, Vec2)>,
}

impl Gesture {
    pub fn apply(
        &mut self,
        events: Vec<Event>,
        view: &mut Viewport,
        bounds: Rect,
        size: Vec2,
        cursor: Option<Pos2>,
    ) -> bool {
        let mut local = self.start.is_some();
        for event in events {
            match event {
                Event::Begin => {
                    self.start = cursor
                        .filter(|p| bounds.contains(*p))
                        .map(|p| (*view, p, Vec2::ZERO));
                    local |= self.start.is_some();
                }
                Event::Update(scale, delta) => {
                    if let Some((initial, anchor, shift)) = &mut self.start
                        && scale.is_finite()
                        && scale > 0.0
                        && delta.is_finite()
                    {
                        // The scale is absolute since Begin. Motion is incremental.
                        *shift += delta;
                        *view = *initial;
                        view.adjust(bounds, size, scale, *anchor, *anchor + *shift);
                        view.editing = initial.editing || view.zoom > 1.0;
                    }
                }
                Event::End(cancelled) => {
                    if let Some((initial, ..)) = self.start.take()
                        && cancelled
                    {
                        *view = initial;
                    }
                }
            }
        }
        local
    }
}

pub struct Touchpad {
    state: State,
    queue: EventQueue<State>,
    // Fields drop in declaration order. Keep the display owner alive past the queue.
    _window: Arc<dyn HasDisplayHandle>,
}

struct State {
    surface: usize,
    manager: Option<gestures::ZwpPointerGesturesV1>,
    seat: Option<(u32, wl_seat::WlSeat)>,
    pointer: Option<(wl_pointer::WlPointer, pinch::ZwpPointerGesturePinchV1)>,
    active: bool,
    events: Vec<Event>,
}

impl Touchpad {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Option<Self> {
        let window = cc.winit_window()?.clone();
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: both handles belong to this live winit window. The guest
        // backend never disconnects, never leaves this thread and is dropped
        // before _window. No proxy or connection escapes Touchpad.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let mut queue = conn.new_event_queue();
        let mut state = State {
            surface: handle.surface.as_ptr() as usize,
            manager: None,
            seat: None,
            pointer: None,
            active: false,
            events: vec![],
        };
        conn.display().get_registry(&queue.handle(), ());
        queue.roundtrip(&mut state).ok()?;
        state.manager.as_ref()?;
        Some(Self {
            state,
            queue,
            _window: window,
        })
    }

    pub fn poll(&mut self, ctx: &Context, connected: bool) {
        self.state.events.clear();
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.release_pointer();
        }
        // winit reads the shared socket. A motionless remote desktop might
        // otherwise have no redraw on which to collect our private queue.
        if connected
            && self.state.pointer.is_some()
            && (self.state.active || ctx.input(|i| i.focused && i.pointer.hover_pos().is_some()))
        {
            ctx.request_repaint_after(Duration::from_millis(if self.state.active {
                16
            } else {
                65
            }));
        }
    }

    pub fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.state.events)
    }
}

impl State {
    fn release_pointer(&mut self) {
        if self.active {
            self.events.push(Event::End(true));
            self.active = false;
        }
        if let Some((pointer, gesture)) = self.pointer.take() {
            gesture.destroy();
            pointer.release();
        }
    }

    fn release_seat(&mut self) {
        self.release_pointer();
        if let Some((_, seat)) = self.seat.take() {
            seat.release();
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.release_seat();
        if let Some(manager) = self.manager.take()
            && manager.version() >= 2
        {
            manager.release();
        }
    }
}

delegate_noop!(State: ignore wl_pointer::WlPointer);
delegate_noop!(State: ignore gestures::ZwpPointerGesturesV1);

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        match e {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "zwp_pointer_gestures_v1" if s.manager.is_none() => {
                    s.manager = Some(r.bind(name, version.min(2), q, ()))
                }
                "wl_seat" if s.seat.is_none() && version >= 5 => {
                    s.seat = Some((name, r.bind(name, 5, q, ())))
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name }
                if s.seat.as_ref().is_some_and(|(id, _)| *id == name) =>
            {
                s.release_seat()
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        s: &mut Self,
        seat: &wl_seat::WlSeat,
        e: wl_seat::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = e
        else {
            return;
        };
        if !caps.contains(wl_seat::Capability::Pointer) {
            s.release_pointer();
        } else if s.pointer.is_none()
            && let Some(manager) = &s.manager
        {
            let pointer = seat.get_pointer(q, ());
            let gesture = manager.get_pinch_gesture(&pointer, q, ());
            s.pointer = Some((pointer, gesture));
        }
    }
}

impl Dispatch<pinch::ZwpPointerGesturePinchV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        e: pinch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            pinch::Event::Begin {
                surface, fingers, ..
            } => {
                s.active = fingers == 2 && surface.id().as_ptr() as usize == s.surface;
                if s.active {
                    s.events.push(Event::Begin);
                }
            }
            pinch::Event::Update { dx, dy, scale, .. } if s.active => {
                s.events
                    .push(Event::Update(scale as f32, vec2(dx as f32, dy as f32)));
            }
            pinch::Event::End { cancelled, .. } if s.active => {
                s.active = false;
                s.events.push(Event::End(cancelled != 0));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn native_scale_is_absolute_and_cancel_restores_the_entire_view() {
        let mut gesture = Gesture::default();
        let mut view = Viewport::default();
        let bounds = Rect::from_min_size(pos2(0., 30.), vec2(1000., 500.));
        let size = vec2(2000., 1000.);
        let p = bounds.center();
        assert!(gesture.apply(
            vec![Event::Begin, Event::Update(1.5, vec2(5., 0.))],
            &mut view,
            bounds,
            size,
            Some(p)
        ));
        assert!(gesture.apply(
            vec![Event::Update(2., vec2(15., 8.))],
            &mut view,
            bounds,
            size,
            None
        ));
        assert_eq!(view.zoom, 2.);
        assert!(view.editing);
        assert_eq!(view.image(bounds, size).center(), p + vec2(20., 8.));
        assert!(gesture.apply(vec![Event::End(true)], &mut view, bounds, size, None));
        assert!(view == Viewport::default());
        assert!(!gesture.apply(
            vec![
                Event::Begin,
                Event::Update(4., Vec2::ZERO),
                Event::End(false)
            ],
            &mut view,
            bounds,
            size,
            Some(pos2(12., 10.))
        ));
        assert!(view == Viewport::default());
        assert!(gesture.apply(
            vec![
                Event::Begin,
                Event::Update(10., Vec2::ZERO),
                Event::End(false)
            ],
            &mut view,
            bounds,
            size,
            Some(p)
        ));
        assert_eq!(view.zoom, 8.);
        assert!(view.editing);
        assert!(!gesture.apply(vec![], &mut view, bounds, size, Some(p)));
    }
}
