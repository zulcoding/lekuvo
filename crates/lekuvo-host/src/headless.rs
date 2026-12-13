//! HeadlessHost — in-memory `OverlayHost` for tests and benchmarks
//! (Stream B's `--bench-anim`): no X server, frames are validated and
//! counted, events are injected by the caller.

use std::collections::VecDeque;
use std::os::unix::io::RawFd;

use crate::{Geometry, HostConfig, HostError, HostEvent, OverlayHost, Rect};

/// In-memory overlay host.
pub struct HeadlessHost {
    bounds: Rect,
    workarea: Geometry,
    input_region: Vec<Rect>,
    keep_above: bool,
    keyboard_focus: bool,
    presented: u64,
    last_frame_len: usize,
    events: VecDeque<HostEvent>,
}

impl HeadlessHost {
    pub fn new(config: &HostConfig) -> Self {
        Self {
            bounds: Rect { x: config.x, y: config.y, width: config.width, height: config.height },
            workarea: Geometry { x: 0, y: 0, width: 1920, height: 1080 },
            input_region: Vec::new(),
            keep_above: false,
            keyboard_focus: false,
            presented: 0,
            last_frame_len: 0,
            events: VecDeque::new(),
        }
    }

    /// Queues an event for the next `poll_events`.
    pub fn inject(&mut self, event: HostEvent) {
        self.events.push_back(event);
    }

    pub fn bounds(&self) -> Rect { self.bounds }
    pub fn input_region(&self) -> &[Rect] { &self.input_region }
    pub fn keep_above(&self) -> bool { self.keep_above }
    pub fn keyboard_focus(&self) -> bool { self.keyboard_focus }
    pub fn presented(&self) -> u64 { self.presented }
    pub fn last_frame_len(&self) -> usize { self.last_frame_len }
}

impl OverlayHost for HeadlessHost {
    fn screen_geometry(&self) -> Geometry { self.workarea }
    fn refresh_rate_hz(&self) -> Option<f64> { Some(60.0) }
    fn set_bounds(&mut self, bounds: Rect) -> Result<(), HostError> {
        self.bounds = bounds;
        self.events.push_back(HostEvent::Configure(Box::new(Geometry {
            x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height,
        })));
        Ok(())
    }
    fn set_input_region(&mut self, rects: &[Rect]) -> Result<(), HostError> {
        self.input_region = rects.to_vec();
        Ok(())
    }
    fn set_keep_above(&mut self, above: bool) -> Result<(), HostError> {
        self.keep_above = above;
        Ok(())
    }
    fn present_rgba(&mut self, frame: &[u8], _damage: Option<(i16, i16, u16, u16)>) -> Result<(), HostError> {
        let expected = self.bounds.width as usize * self.bounds.height as usize * 4;
        if frame.len() != expected {
            return Err(HostError::FrameSize { given: frame.len(), expected });
        }
        self.presented += 1;
        self.last_frame_len = frame.len();
        Ok(())
    }
    fn poll_events(&mut self, _timeout_ms: i32) -> Result<Vec<HostEvent>, HostError> {
        Ok(self.events.drain(..).collect())
    }
    fn wake_fd(&self) -> Option<RawFd> { None }
    fn set_keyboard_focus(&mut self, focus: bool) -> Result<(), HostError> {
        self.keyboard_focus = focus;
        self.events.push_back(HostEvent::FocusChanged(focus));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_present_poll_round_trip() {
        let mut host = HeadlessHost::new(&HostConfig { width: 100, height: 50, x: 0, y: 0 });
        host.set_bounds(Rect { x: 10, y: 20, width: 100, height: 50 }).unwrap();
        host.present_rgba(&vec![0u8; 100 * 50 * 4], None).unwrap();
        assert_eq!(host.presented(), 1);
        let events = host.poll_events(0).unwrap();
        assert!(matches!(events[0], HostEvent::Configure(_)));
        assert!(host.present_rgba(&[0u8; 4], None).is_err());
        // Key contract: focus request + injected key round-trip.
        host.set_keyboard_focus(true).unwrap();
        assert!(host.keyboard_focus());
        host.inject(HostEvent::KeyPress {
            keycode: 38,
            keysym: 0x61,
            text: Some("a".to_owned()),
            modifiers: crate::Modifiers::default(),
        });
        let events = host.poll_events(0).unwrap();
        assert!(matches!(events[0], HostEvent::FocusChanged(true)));
        assert!(matches!(&events[1], HostEvent::KeyPress { text: Some(t), .. } if t == "a"));
        // Release contract: focus actually drops + event emitted.
        host.set_keyboard_focus(false).unwrap();
        assert!(!host.keyboard_focus());
        let events = host.poll_events(0).unwrap();
        assert!(matches!(events[0], HostEvent::FocusChanged(false)));
    }
}
