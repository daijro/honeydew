//! Fade handles on playlist audio clips (a Honeydew addition, #216 and #148, 0.5.6).
//!
//! A fade is the clip's own VOL envelope (`PointKey::Envelope(0)`, the audio clip editor's VOL lane), so a song keeps
//! no new data and FL Studio Mobile plays it: a fade-in is a point at 0 on the window's first content tick and the next
//! point, a fade-out a point at 0 on its last and the point before. Only a clip whose window plays inside one loop pass
//! takes fades (as the third handle's clips, [`super::scalable`]): a looping one would repeat them with the loop.
//!
//! - **Look** ([`paint`]): over each fade of every clip, above its line from the clip box's bottom corner to its top
//!   where the fade ends, a `background` α 0.35 shade, and the line t wide in `text`.
//! - **Handles** ([`handles`]): only on the selected clip while its start and end handles show (not on a group, a
//!   quiet selection or a box under 2 × 1.2 U), drawn over the selection: at each top corner a `text` disc 0.3 U in
//!   radius with a device pixel of `menuFill` α 0.3 round it, centred on the box's top edge at the fade's end, held
//!   0.3 U inside the box.
//! - **Touch.** A handle's zone is 1.5 U wide about its disc, inside the box's sides, from 0.75 U above the box's top
//!   to 0.6 U below it. It takes a touch-down anywhere in the grid before anything else, the clip above or the empty
//!   track space there and the selected clip's body and start and end handles included (the nearest disc's where two
//!   meet, [`hit`]), and the floating row keeps clear of it. A tap or a long press there is the clip's; a move (out of
//!   the calm zone) drags the handle, the selection left as it was.
//! - **Why** (0.5.6, on a phone a drag there resized or moved the clip): at 0.14 U the discs were
//!   barely visible, and their zones, inside the box under the top edge, were too small for a finger aimed at a disc
//!   on the edge: a touch a little low or beside it moved the clip or trimmed it with the start handle, and one above the
//!   edge landed on the track above. Above the top edge no move or resize of the clip starts, so the zone reaches up
//!   there; on the selected clip only, a drag on any other clip still moves it from anywhere on its body.
//! - **Drag** ([`dragged`]): the fade's length moves with the finger (in for the left handle, out for the right), in
//!   whole ticks without snapping, from 0 up to what the other fade leaves of the window. Its edit is ongoing, and one
//!   final edit (one undo step) at the release if it changed; a pinch puts it back, an edit from outside (an undo) ends
//!   it.
//! - **Points.** The old fades' 0 ends go first. A fade-in removes the points over it and runs from 0 at the window's
//!   start to the curve's value where it ends (the slot's Level without an envelope); a fade-out likewise down to 0 at
//!   the window's end. A fade-out alone also keeps a point on the start at the curve's value (a play from there must not
//!   keep the 0 the last one ended on). With neither fade and every point at the slot's Level, the envelope goes.

use eframe::egui::{self, Id, Painter, Pos2, Rect, Shape, Stroke, pos2};
use honeydew_audio::drums::LEVEL;

use super::{ClipRef, Clips, FRAME_A, TimeAxis, Touch, end_tick, find, find_mut, wrap};
use crate::song::points::{self, Point, PointKey, raw};
use crate::song::{Clip, PPQ};
use crate::theme::Rgba;
use crate::ui::views::AppCtx;
use crate::ui::{UiCtx, primary_down_live};

/// The envelope a fade lives on: VOL, the slot's Level.
const VOL: PointKey = PointKey::Envelope(0);
/// A handle's disc radius, and the least inset of its centre from the clip box's side, in U.
const DISC: [f32; 2] = [0.3, 0.3];
/// A handle's touch zone, inside the clip box's sides: this wide about the disc, and from this far above the box's top
/// to this far below it, in U.
const ZONE: [f32; 3] = [1.5, 0.75, 0.6];
/// The handles show on a clip box at least this wide and tall, in U.
const MIN_BOX: [f32; 2] = [2.0, 1.2];
/// A fade's shade: `background` at this alpha.
const SHADE_A: f32 = 0.35;

/// Which fade, by its handle: the top-left corner's or the top-right's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    In,
    Out,
}

/// A fade handle's drag.
pub(super) struct FadeDrag {
    r: ClipRef,
    side: Side,
    /// The song tick under the press.
    from: f64,
    /// The clip as the drag found it.
    orig: Clip,
    /// The VOL points it last left: anything else means the song changed under it (an undo), which ends it.
    last: Vec<Point>,
    /// It made an ongoing edit, so its release makes the final one.
    edited: bool,
}

/// The content ticks [s, e] of `clip`'s window and its slot's Level as stored, when it takes fades: an audio clip (a
/// `CLSm` slot) whose window ends inside the loop pass it starts in.
fn window(clip: &Clip) -> Option<(u32, u32, u16)> {
    let level = raw(clip.file.sample.as_deref()?.params[LEVEL]);
    let lp = clip.loop_ticks()?;
    let s = wrap(clip.offset_beats, clip.loop_len_beats) * f64::from(PPQ);
    let e = (s + clip.visible_ticks() + 1e-6).floor();
    (e <= lp && e > s.round()).then(|| (s.round() as u32, e as u32, level))
}

/// The fades (in, out) in ticks that `pts` hold in the window [s, e].
fn lengths_in(pts: &[Point], s: u32, e: u32) -> (u32, u32) {
    let fin = (pts.iter().rposition(|p| p.tick == s))
        .filter(|&i| pts[i].value == 0)
        .and_then(|i| pts.get(i + 1))
        .filter(|p| p.tick <= e)
        .map_or(0, |p| p.tick - s);
    let fout = (pts.iter().position(|p| p.tick == e))
        .filter(|&i| i > 0 && pts[i].value == 0)
        .map(|i| pts[i - 1])
        .filter(|p| p.tick >= s)
        .map_or(0, |p| e - p.tick);
    (fin, fout)
}

/// `clip`'s fades (in, out) in ticks, `None` when it takes none.
pub(super) fn lengths(clip: &Clip) -> Option<(u32, u32)> {
    let (s, e, _) = window(clip)?;
    Some(lengths_in(&points::points(clip, VOL), s, e))
}

/// The curve of `pts` at tick `t`: on the line between the points about it, the first's value before them and the
/// last's after; `level` without any.
fn value_at(pts: &[Point], t: u32, level: u16) -> u16 {
    let mut pts = pts.to_vec();
    match points::break_at(&mut pts, t) {
        Some(i) => pts[i].value,
        None => (pts.iter().rev().find(|p| p.tick < t).or(pts.first())).map_or(level, |p| p.value),
    }
}

/// The VOL points after `side`'s handle of `clip` (as the drag found it) moved `delta` ticks (module docs). `None` when
/// the clip takes no fades.
pub(super) fn dragged(clip: &Clip, side: Side, delta: f64) -> Option<Vec<Point>> {
    let (s, e, level) = window(clip)?;
    let mut pts = points::points(clip, VOL);
    let (fin, fout) = lengths_in(&pts, s, e);
    // The curve under the fades: their 0 ends go.
    let ends = [
        pts.iter().rposition(|p| p.tick == s).filter(|_| fin > 0),
        pts.iter().position(|p| p.tick == e).filter(|_| fout > 0),
    ];
    let mut i = 0;
    pts.retain(|_| {
        i += 1;
        !ends.contains(&Some(i - 1))
    });
    let len = |old: u32, d: f64, other: u32| {
        let room = f64::from(e - s - other.min(e - s));
        (f64::from(old) + d).round().clamp(0.0, room) as u32
    };
    let (fin, fout) = match side {
        Side::In => (len(fin, delta, fout), fout),
        Side::Out => (fin, len(fout, -delta, fin)),
    };
    if fin == 0 && fout == 0 && pts.iter().all(|p| p.value == level) {
        return Some(Vec::new());
    }
    let pt = |tick, value| Point {
        tick,
        value,
        ..Point::default()
    };
    if fin == 0 && fout > 0 && !pts.iter().any(|p| p.tick <= s) {
        let held = pt(s, value_at(&pts, s, level));
        points::insert(&mut pts, held);
    }
    if fin > 0 {
        let m = s + fin;
        let v = value_at(&pts, m, level);
        pts.retain(|p| !(s..=m).contains(&p.tick));
        points::insert(&mut pts, pt(s, 0));
        points::insert(&mut pts, pt(m, v));
    }
    if fout > 0 {
        let m = e - fout;
        let v = value_at(&pts, m, level);
        pts.retain(|p| !(m..=e).contains(&p.tick));
        points::insert(&mut pts, pt(m, v));
        points::insert(&mut pts, pt(e, 0));
    }
    Some(pts)
}

/// The x where `clip`'s fades end on screen, `axis` placing its song ticks, and the fades in ticks; `None` when it takes
/// none.
fn ends(clip: &Clip, axis: TimeAxis) -> Option<((f32, f32), (u32, u32))> {
    let (fin, fout) = lengths(clip)?;
    let x_in = axis.x(f64::from(clip.start_tick) + f64::from(fin));
    let x_out = axis.x(end_tick(clip) - f64::from(fout));
    Some(((x_in, x_out), (fin, fout)))
}

/// Paints `clip`'s fades over its clip box `b`, `axis` placing its song ticks (module docs).
pub(super) fn paint(painter: &Painter, cx: &UiCtx, clip: &Clip, b: Rect, axis: TimeAxis) {
    let Some(((x_in, x_out), (fin, fout))) = ends(clip, axis) else {
        return;
    };
    let (m, c) = (cx.m, &cx.theme.colors);
    let body = painter.with_clip_rect(painter.clip_rect().intersect(b));
    let shade = Rgba {
        a: SHADE_A,
        ..c.background
    };
    let line = Stroke::new(m.t(), c.text.to_color32());
    let (top, bottom) = (b.top(), b.bottom());
    for (len, edge, x) in [(fin, b.left(), x_in), (fout, b.right(), x_out)] {
        if len == 0 {
            continue;
        }
        let (corner, end) = (pos2(edge, bottom), pos2(x, top));
        // Clockwise on screen either way.
        let tri = if edge < x {
            vec![corner, pos2(edge, top), end]
        } else {
            vec![corner, end, pos2(edge, top)]
        };
        body.add(Shape::convex_polygon(tri, shade.to_color32(), Stroke::NONE));
        body.line_segment([corner, end], line);
    }
}

/// Paints the selected `clip`'s fade handles on its clip box `b`, `axis` placing its song ticks (module docs). Returns
/// their touch zones: none on a clip that takes no fades or a box under 2 × 1.2 U.
pub(super) fn handles(
    painter: &Painter,
    cx: &UiCtx,
    clip: &Clip,
    b: Rect,
    axis: TimeAxis,
) -> Vec<(Side, Rect)> {
    let (m, c) = (cx.m, &cx.theme.colors);
    let Some(((x_in, x_out), _)) =
        ends(clip, axis).filter(|_| b.width() >= m.u(MIN_BOX[0]) && b.height() >= m.u(MIN_BOX[1]))
    else {
        return Vec::new();
    };
    let ring = Rgba {
        a: FRAME_A,
        ..c.menu_fill
    };
    let (r, inset, half) = (m.u(DISC[0]), m.u(DISC[1]), m.u(ZONE[0]) / 2.0);
    let ys = b.top() - m.u(ZONE[1])..=b.top() + m.u(ZONE[2]);
    [(Side::In, x_in), (Side::Out, x_out)]
        .map(|(side, x)| {
            let at = pos2(x.clamp(b.left() + inset, b.right() - inset), b.top());
            painter.circle_filled(at, r + 1.0 / m.ppp(), ring.to_color32());
            painter.circle_filled(at, r, c.text.to_color32());
            let xs = (at.x - half).max(b.left())..=(at.x + half).min(b.right());
            (side, Rect::from_x_y_ranges(xs, ys.clone()))
        })
        .to_vec()
}

/// The fade handle of clip `r` whose zone (of `zones`, as [`handles`] gave them) holds `p`: the nearest disc's where two
/// do.
pub(super) fn hit(zones: &[(ClipRef, Side, Rect)], r: ClipRef, p: Pos2) -> Option<Side> {
    (zones.iter())
        .filter(|z| z.0 == r && z.2.contains(p))
        .min_by(|a, b| {
            let d = |z: &&(ClipRef, Side, Rect)| (z.2.center().x - p.x).abs();
            d(a).total_cmp(&d(b))
        })
        .map(|z| z.1)
}

impl Clips {
    /// A touch on a fade handle's zone of clip `r` that moved: the handle's drag, the selection as before the touch.
    pub(super) fn start_fade(&mut self, app: &AppCtx, r: ClipRef, touch: &Touch, axis: TimeAxis) {
        self.selected = touch.prior;
        if let (Some(side), Some(clip)) = (touch.fade, find(app.song, r)) {
            self.fade = Some(FadeDrag {
                r,
                side,
                from: axis.tick(touch.origin.x),
                orig: clip.clone(),
                last: points::points(clip, VOL),
                edited: false,
            });
        }
    }

    /// Moves the dragged fade handle to the pointer (module docs).
    pub(super) fn follow_fade(&mut self, ui: &egui::Ui, app: &mut AppCtx, axis: TimeAxis) {
        // Every frame, for its latch: a press held over a focus loss is up, and moves nothing while it lasts.
        let down = primary_down_live(ui, Id::new("clip_fade"));
        let (pos, multi) = ui.input(|i| {
            let pos = (i.pointer.interact_pos()).filter(|_| down || !i.pointer.primary_down());
            (pos, i.multi_touch().is_some())
        });
        let Some(mut drag) = self.fade.take() else {
            return;
        };
        let Some(clip) = find_mut(app.song, drag.r).filter(|c| points::points(c, VOL) == drag.last)
        else {
            return;
        };
        if multi {
            if drag.edited {
                points::set_points(clip, VOL, points::points(&drag.orig, VOL));
                app.song_edited(true);
            }
            return;
        }
        let delta = pos.map(|p| axis.tick(p.x) - drag.from);
        if let Some(pts) = delta.and_then(|d| dragged(&drag.orig, drag.side, d))
            && pts != drag.last
        {
            points::set_points(clip, VOL, pts.clone());
            (drag.last, drag.edited) = (pts, true);
            app.song_edited(false);
        }
        if down {
            self.fade = Some(drag);
        } else if drag.edited {
            app.song_edited(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::song::points::raw;
    use crate::song::{Lane, LaneKind, SamplerSlot};

    #[test]
    fn a_fade_handle_drag_sets_its_fade_on_the_vol_envelope_and_back_to_none_clears_it() {
        // A clip 3 beats long in a 4-beat loop (window ticks 0..384), at its slot's default Level L.
        let mut lane = Lane::new(LaneKind::Audio);
        let clip = lane.add_clip(0, 4.0);
        clip.visible_len_beats = 3.0;
        clip.file.sample = Some(Box::new(SamplerSlot::default()));
        let mut clip = clip.clone();
        let l = raw(SamplerSlot::default().params[0]);
        let drag = |clip: &mut Clip, side, delta| {
            let pts = dragged(clip, side, delta).expect("a clip that takes fades");
            points::set_points(clip, VOL, pts);
            let pts = points::points(clip, VOL);
            pts.iter().map(|p| (p.tick, p.value)).collect::<Vec<_>>()
        };
        // The fade-out handle half a beat left (a fraction of a tick rounds): from L down to 0 at the end, with L
        // held from the start so a play from there does not keep the 0 the last one ended on.
        assert_eq!(
            drag(&mut clip, Side::Out, -64.4),
            [(0, l), (320, l), (384, 0)]
        );
        // The fade-in handle a beat right: from 0 at the start up to the level there.
        let both = [(0, 0), (128, l), (320, l), (384, 0)];
        assert_eq!(drag(&mut clip, Side::In, 128.0), both);
        // Dragged on past the fade-out, it stops where that starts.
        assert_eq!(
            drag(&mut clip, Side::In, 1000.0),
            [(0, 0), (320, l), (384, 0)]
        );
        // Both handles back past their corners: no envelope at all.
        drag(&mut clip, Side::In, -1000.0);
        assert_eq!(drag(&mut clip, Side::Out, 1000.0), []);
        // A window that runs past its loop pass takes none.
        clip.visible_len_beats = 5.0;
        assert_eq!(dragged(&clip, Side::In, 128.0), None);
    }
}
