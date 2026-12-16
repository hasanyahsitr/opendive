//! Transient desktop feedback. A visual change is evidence of a response,
//! never proof that the goal was met or that another action is safe.
use crate::{capture::capture_monitor_raw, coords::MonitorBounds, schema::AgentAction};
use image::RgbaImage;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Interaction {
    Click,
    Type,
    Scroll,
    Key,
    Drag,
    PageUp,
    PageDown,
}
impl Interaction {
    pub fn from_batch(actions: &[AgentAction]) -> Option<Self> {
        use AgentAction::*;
        actions.iter().rev().find_map(|a| match a {
            Click { .. } | ClickElement { .. } | DoubleClick { .. } | RightClick { .. } => {
                Some(Self::Click)
            }
            TypeText { .. } => Some(Self::Type),
            Scroll { .. } => Some(Self::Scroll),
            Hotkey { .. } => Some(Self::Key),
            DragPath { .. } | DragDrop { .. } => Some(Self::Drag),
            _ => None,
        })
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Click => "ui:click",
            Self::Type => "ui:type",
            Self::Scroll => "ui:scroll",
            Self::Key => "ui:key",
            Self::Drag => "ui:drag",
            Self::PageUp => "ui:pageup",
            Self::PageDown => "ui:pagedown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    Changed(u64),
    Quiet,
    Unknown,
}
impl Effect {
    pub fn prompt(self) -> &'static str {
        match self {
            Self::Changed(_)=>"The screen reacted. Inspect the new UI and verify the goal before claiming success. A visual change alone is not proof.",
            Self::Quiet=>"No visual response was detected. The input may have succeeded silently. Verify the target, inspect the result and change strategy. Never repeat a submission, typed text or click blindly.",
            Self::Unknown=>"The last input was dispatched but could not be verified. Re-identify the current window and inspect its state before proceeding.",
        }
    }
}

// A sparse comparison of the raw frame avoids encoding more JPEGs or drawing
// accessibility badges during the wait. Never serialize these pixels.
#[derive(Clone)]
pub struct Probe {
    bounds: MonitorBounds,
    pixels: Vec<[u8; 3]>,
}
fn sample(img: &RgbaImage) -> impl Iterator<Item = [u8; 3]> + '_ {
    img.rows()
        .step_by(6)
        .flat_map(|row| row.step_by(6).map(|p| [p[0], p[1], p[2]]))
}
impl Probe {
    pub fn new(img: &RgbaImage, bounds: MonitorBounds) -> Self {
        Self {
            bounds,
            pixels: sample(img).collect(),
        }
    }
    pub fn same_frame(&self, other: &Probe) -> bool {
        self.bounds == other.bounds
            && self.pixels.len() == other.pixels.len()
            && self
                .pixels
                .iter()
                .zip(&other.pixels)
                .filter(|(a, b)| a.iter().zip(b.iter()).any(|(&x, &y)| x.abs_diff(y) > 24))
                .take(8)
                .count()
                < 8
    }

    // Require a response close to the click, or changes across several
    // independent regions. A remote blinking cursor is not a click result.
    fn changed(
        &self,
        img: &RgbaImage,
        bounds: MonitorBounds,
        point: Option<(u16, u16)>,
    ) -> Option<bool> {
        if bounds != self.bounds
            || img.dimensions() != (bounds.width, bounds.height)
            || bounds.width == 0
            || bounds.height == 0
        {
            return None;
        }
        let target = point.map(|(x, y)| {
            let (u, v) = crate::coords::normalized_to_screen(x, y, &bounds);
            ((u - bounds.origin_x) as u32, (v - bounds.origin_y) as u32)
        });
        let cols = bounds.width.div_ceil(6);
        let mut nearby = 0;
        let mut tiles = [0u8; 16];
        let mut active = 0;
        for (i, (a, b)) in self.pixels.iter().zip(sample(img)).enumerate() {
            if !a.iter().zip(b).any(|(&x, y)| x.abs_diff(y) > 24) {
                continue;
            }
            let (x, y) = ((i as u32 % cols) * 6, (i as u32 / cols) * 6);
            if target.is_none_or(|(u, v)| x.abs_diff(u) <= 84 && y.abs_diff(v) <= 64) {
                nearby += 1;
                if nearby >= 8 {
                    return Some(true);
                }
            }
            let tile = &mut tiles[((y * 4 / bounds.height) * 4 + x * 4 / bounds.width) as usize];
            *tile = tile.saturating_add(1);
            if *tile == 16 {
                active += 1;
            }
            if active >= 5 {
                return Some(true);
            }
        }
        Some(false)
    }
    /// Recheck a small unannotated patch before executing a delayed pixel
    /// click. Ignore animation elsewhere on the page.
    fn target_matches(&self, img: &RgbaImage, b: MonitorBounds, x: u16, y: u16) -> bool {
        if b != self.bounds || (b.width, b.height) != img.dimensions() {
            return false;
        }
        let (sx, sy) = crate::coords::normalized_to_screen(x, y, &b);
        let (cx, cy) = ((sx - b.origin_x) as u32 / 6, (sy - b.origin_y) as u32 / 6);
        let (cols, rows) = (b.width.div_ceil(6), b.height.div_ceil(6));
        let mut changed = 0;
        let mut total = 0;
        for r in cy.saturating_sub(6)..(cy + 7).min(rows) {
            for c in cx.saturating_sub(6)..(cx + 7).min(cols) {
                let old = self.pixels[(r * cols + c) as usize];
                let new = img.get_pixel(6 * c, 6 * r);
                if old.iter().zip(new.0).any(|(a, b)| a.abs_diff(b) > 28) {
                    changed += 1;
                }
                total += 1;
            }
        }
        total > 0 && changed * 10 <= total
    }
    pub fn still_matches(&self, index: usize, x: u16, y: u16) -> bool {
        capture_monitor_raw(Some(index), None)
            .is_ok_and(|(img, b, idx, ..)| idx == index && self.target_matches(&img, b, x, y))
    }

    pub fn observe(
        &self,
        index: usize,
        budget_ms: u64,
        cancel: &CancellationToken,
        point: Option<(u16, u16)>,
        grace: bool,
    ) -> Effect {
        let start = Instant::now();
        let limit = if grace { budget_ms.max(500) } else { budget_ms };
        for time in [30, budget_ms / 2, budget_ms, limit] {
            if cancel.is_cancelled() {
                return Effect::Unknown;
            }
            std::thread::sleep(Duration::from_millis(time).saturating_sub(start.elapsed()));
            if cancel.is_cancelled() {
                return Effect::Unknown;
            }
            let Ok((img, b, idx, ..)) = capture_monitor_raw(Some(index), None) else {
                return Effect::Unknown;
            };
            if idx != index {
                return Effect::Unknown;
            }
            match self.changed(&img, b, point) {
                Some(true) => return Effect::Changed(start.elapsed().as_millis() as u64),
                None => return Effect::Unknown,
                Some(false) => {}
            }
            if start.elapsed() >= Duration::from_millis(limit) {
                break;
            }
        }
        Effect::Quiet
    }
}

/// Detect alternating screens (ABAB, ABCABC, ABCDABCD). Only task-local
/// fingerprints are kept. A scroll through new content is genuine progress.
#[derive(Default)]
pub struct Progress {
    recent: Vec<u64>,
    redirected: bool,
}
#[derive(Debug, PartialEq)]
pub enum Decision {
    Proceed,
    Replan,
    Stop,
}
impl Progress {
    pub fn check(
        &mut self,
        probe: &Probe,
        app: Option<&str>,
        title: &str,
        actions: &[AgentAction],
    ) -> Decision {
        use std::hash::{DefaultHasher, Hash, Hasher};
        if actions.is_empty() {
            return Decision::Proceed;
        }
        let mut hash = DefaultHasher::new();
        (app, title, probe.bounds.origin_x, probe.bounds.origin_y).hash(&mut hash);
        for rgb in probe.pixels.iter().step_by(23) {
            rgb.map(|c| c >> 4).hash(&mut hash);
        }
        let mut batch = serde_json::to_value(actions).unwrap_or_default();
        if let Some(items) = batch.as_array_mut() {
            for action in items.iter_mut().filter_map(|a| a.as_object_mut()) {
                action.remove("label");
            }
        }
        batch.to_string().hash(&mut hash);
        let next = hash.finish();
        let n = self.recent.len();
        if (2..=4).any(|period| {
            n >= period * 2
                && next == self.recent[n - period]
                && self.recent[n - period..] == self.recent[n - period * 2..n - period]
        }) {
            if self.redirected {
                return Decision::Stop;
            }
            self.redirected = true;
            return Decision::Replan;
        }
        if n == 8 {
            self.recent.remove(0);
        }
        self.recent.push(next);
        Decision::Proceed
    }
}

// Ignore presentation-only labels. Repeated typing and Enter can send twice
// even when the planner phrases the same action differently.
pub fn repeated_input(previous: &[AgentAction], next: &[AgentAction]) -> bool {
    use AgentAction::*;
    previous.iter().any(|a| {
        next.iter().any(|b| match (a, b) {
            (TypeText { text: x, .. }, TypeText { text: y, .. }) => !x.is_empty() && x == y,
            (ClickElement { id: x, .. }, ClickElement { id: y, .. }) => x == y,
            (
                Click { x, y, .. } | DoubleClick { x, y, .. } | RightClick { x, y, .. },
                Click { x: u, y: v, .. }
                | DoubleClick { x: u, y: v, .. }
                | RightClick { x: u, y: v, .. },
            ) => x.abs_diff(*u) <= 3 && y.abs_diff(*v) <= 3,
            (Hotkey { keys: x }, Hotkey { keys: y }) => {
                x == y
                    || x.iter()
                        .map(|k| crate::keys::parse_canonical_key(k))
                        .eq(y.iter().map(|k| crate::keys::parse_canonical_key(k)))
            }
            _ => false,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_screen_ignores_noise_and_rejects_monitor_changes() {
        let mut b = MonitorBounds {
            width: 640,
            height: 480,
            ..Default::default()
        };
        let mut img = RgbaImage::from_pixel(640, 480, image::Rgba([252; 4]));
        let p = Probe::new(&img, b);
        img.put_pixel(0, 0, image::Rgba([0; 4]));
        assert_eq!(p.changed(&img, b, None), Some(false));
        for x in 18..45 {
            for y in 120..144 {
                img.put_pixel(x, y, image::Rgba([50; 4]));
            }
        }
        assert_eq!(p.changed(&img, b, None), Some(true));
        assert!(p.target_matches(&img, b, 850, 900));
        assert_eq!(p.changed(&img, b, Some((850, 900))), Some(false));
        assert_eq!(p.changed(&img, b, Some((50, 260))), Some(true));
        assert!(!p.same_frame(&Probe::new(&img, b)));
        for x in 0..90 {
            for y in 90..180 {
                img.put_pixel(x, y, image::Rgba([5; 4]));
            }
        }
        assert!(!p.target_matches(&img, b, 45, 275));
        b.origin_x = 10;
        assert_eq!(p.changed(&img, b, None), None);
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(p.observe(0, 200, &cancel, None, false), Effect::Unknown);
    }
    #[test]
    fn cycles_redirect_once_then_stop_but_changing_pages_can_continue() {
        let mut progress = Progress::default();
        let frame = |color| Probe {
            bounds: Default::default(),
            pixels: vec![[color; 3]; 90],
        };
        let action = |x, label: &str| AgentAction::Click {
            x,
            y: 250,
            label: Some(label.into()),
            button: None,
        };
        for i in 0..4 {
            let side = i % 2;
            assert_eq!(
                progress.check(
                    &frame(side * 32),
                    Some("app"),
                    "window",
                    &[action(side.into(), "A")]
                ),
                Decision::Proceed
            );
        }
        for expected in [Decision::Replan, Decision::Stop] {
            assert_eq!(
                progress.check(
                    &frame(0),
                    Some("app"),
                    "window",
                    &[action(0, "different label")]
                ),
                expected
            );
        }
        assert_eq!(
            progress.check(&frame(0), Some("other"), "window", &[action(0, "A")]),
            Decision::Proceed
        );
        let mut progress = Progress::default();
        for i in 0..12 {
            assert_eq!(
                progress.check(
                    &frame(i * 16),
                    None,
                    "document",
                    &[AgentAction::Scroll {
                        x: None,
                        y: None,
                        dx: 0,
                        dy: 3
                    }]
                ),
                Decision::Proceed
            );
        }
    }
    #[test]
    fn protects_against_repeated_input_with_different_labels() {
        let click = |x, label: &str| AgentAction::Click {
            x,
            y: 400,
            label: Some(label.into()),
            button: None,
        };
        assert!(repeated_input(&[click(18, "a")], &[click(19, "b")]));
        assert!(!repeated_input(&[click(18, "a")], &[click(38, "b")]));
        let text = |submit| AgentAction::TypeText {
            text: "hello".into(),
            submit,
        };
        assert!(repeated_input(&[text(true)], &[text(false)]));
    }
}
