//! The AI's pointer: glides to whatever a tool call changed, so the user can follow along.
//! It is only a picture. The changes themselves are applied at once, and the real mouse is untouched.

use crate::layout::PaneId;
use eframe::egui::{
    Align2, Color32, Context, FontId, Id, LayerId, Order, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, vec2,
};
use std::collections::VecDeque;
use std::time::Duration;

const GLIDE: f32 = 0.45;
const DWELL: f32 = 0.7;
const LINGER: f32 = 1.4;
const FADE: f32 = 0.4;
/// Agents can call faster than the pointer moves; older stops are skipped rather than queued up.
const MAX_QUEUE: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Header(PaneId),
    Body(PaneId),
    LayoutButton,
    AppearanceButton,
    At(Pos2),
}

#[derive(Clone, Debug)]
pub struct Stop {
    pub target: Target,
    pub label: String,
    pub color: Color32,
}

#[derive(Default)]
pub struct Ghost {
    queue: VecDeque<Stop>,
    current: Option<(Stop, f64)>,
    from: Option<Pos2>,
    at: Option<Pos2>,
}

impl Ghost {
    pub fn go(&mut self, stop: Stop) {
        if self.queue.len() == MAX_QUEUE {
            self.queue.pop_front();
        }
        self.queue.push_back(stop);
    }

    /// Advance to time `now`. Returns the position, seconds since arrival and opacity.
    fn step(&mut self, now: f64, start: Pos2, locate: impl Fn(Target) -> Option<Pos2>) -> Option<(Pos2, f32, f32)> {
        let done = self.current.as_ref().is_none_or(|(_, t)| (now - t) as f32 > GLIDE + DWELL);
        if done && let Some(next) = self.queue.pop_front() {
            self.from = Some(self.at.unwrap_or(start));
            self.current = Some((next, now));
        }
        let (stop, since) = self.current.as_ref()?;
        let age = (now - since) as f32;
        // A target can vanish, for example when its pane is closed: stay put then.
        let to = locate(stop.target).or(self.at).unwrap_or(start);
        let t = (age / GLIDE).clamp(0.0, 1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        let pos = self.from.unwrap_or(start).lerp(to, eased);
        self.at = Some(pos);
        let fading = age - GLIDE - LINGER;
        if fading > FADE {
            self.current = None;
            self.at = None;
            return None;
        }
        Some((pos, age - GLIDE, 1.0 - (fading / FADE).clamp(0.0, 1.0)))
    }

    pub fn show(&mut self, ctx: &Context, locate: impl Fn(Target) -> Option<Pos2>) {
        let screen = ctx.content_rect();
        let now = ctx.input(|i| i.time);
        let Some((pos, arrived, alpha)) = self.step(now, screen.center(), locate) else { return };
        let Some((stop, _)) = &self.current else { return };
        let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("ai-pointer")));
        let color = stop.color.gamma_multiply(alpha);
        let white = Color32::WHITE.gamma_multiply(alpha);

        if (0.0..0.5).contains(&arrived) {
            let t = arrived / 0.5;
            let ring = Stroke::new(2.5, stop.color.gamma_multiply(1.0 - t));
            painter.circle_stroke(pos, 5.0 + 22.0 * t, ring);
        }

        let press = if (0.0..0.12).contains(&arrived) { 0.85 } else { 1.0 };
        let p = |x: f32, y: f32| pos + vec2(x, y) * 1.35 * press;
        let (tip, left, notch, right) = (p(0.0, 0.0), p(4.5, 16.0), p(7.5, 9.5), p(14.5, 7.0));
        let shadow = Color32::from_black_alpha((70.0 * alpha) as u8);
        let outline = |offset: Vec2, stroke| {
            Shape::closed_line([tip, left, notch, right].map(|q| q + offset).to_vec(), stroke)
        };
        painter.add(outline(vec2(1.0, 2.0), Stroke::new(5.0, shadow)));
        painter.add(outline(Vec2::ZERO, Stroke::new(3.5, white)));
        // The arrow is concave, and egui fills only convex shapes.
        painter.add(Shape::convex_polygon(vec![tip, left, notch], color, Stroke::NONE));
        painter.add(Shape::convex_polygon(vec![tip, notch, right], color, Stroke::NONE));

        let c = stop.color;
        let light = u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b()) > 1400;
        let ink = if light { Color32::from_gray(25) } else { Color32::WHITE }.gamma_multiply(alpha);
        let text = painter.layout_no_wrap(stop.label.clone(), FontId::proportional(12.5), ink);
        let size = text.size() + vec2(16.0, 8.0);
        // Keep the label inside the window near the right and bottom edges.
        let x = (pos.x + 16.0).min(screen.max.x - size.x - 6.0);
        let y = if pos.y + 26.0 + size.y > screen.max.y { pos.y - size.y - 6.0 } else { pos.y + 26.0 };
        let pill = Rect::from_min_size(Pos2::new(x, y), size);
        painter.rect(pill, size.y / 2.0, color, Stroke::new(1.0, white), StrokeKind::Outside);
        let at = Align2::CENTER_CENTER.align_size_within_rect(text.size(), pill).min;
        painter.galley(at, text, ink);
        ctx.request_repaint_after(Duration::from_millis(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn stop(x: f32) -> Stop {
        Stop { target: Target::At(pos2(x, 0.0)), label: String::new(), color: Color32::RED }
    }

    #[test]
    fn visits_each_stop_then_disappears() {
        let locate = |t| if let Target::At(p) = t { Some(p) } else { None };
        let mut g = Ghost::default();
        assert!(g.step(0.0, Pos2::ZERO, locate).is_none());
        g.go(stop(100.0));
        g.go(stop(200.0));
        assert_eq!(g.step(1.0, Pos2::ZERO, locate).unwrap().0.x, 0.0);
        assert_eq!(g.step(1.5, Pos2::ZERO, locate).unwrap().0.x, 100.0);
        assert_eq!(g.step(2.3, Pos2::ZERO, locate).unwrap().0.x, 100.0);
        assert_eq!(g.step(2.9, Pos2::ZERO, locate).unwrap().0.x, 200.0);
        assert!(g.step(9.0, Pos2::ZERO, locate).is_none());
    }

    #[test]
    fn stays_put_when_the_target_is_gone() {
        let mut g = Ghost::default();
        g.go(Stop { target: Target::Header(1), ..stop(0.0) });
        let at = |_| Some(pos2(50.0, 50.0));
        g.step(0.0, Pos2::ZERO, at);
        g.step(0.5, Pos2::ZERO, at);
        assert_eq!(g.step(0.6, Pos2::ZERO, |_| None).unwrap().0, pos2(50.0, 50.0));
    }
}
