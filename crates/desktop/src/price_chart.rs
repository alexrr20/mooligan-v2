//! An animated price history line chart, drawn on a `canvas`.
//!
//! The chart is a plain value: the owning view keeps the hover state and
//! wraps it in `with_animation`, feeding the eased progress to
//! [`PriceChart::progress`]. The line then draws itself left to right, with
//! its area fill following. [`ChartBounds`] reports where the plot landed so
//! the view can map the mouse to the nearest day.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::{
    Bounds, Canvas, Corners, Edges, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled as _,
    canvas, fill, linear_color_stop, linear_gradient, point, px, size,
};
use scrollrack_core::prices::PricePoint;

/// Room above and below the line so the stroke and hover dot aren't clipped.
const INSET_Y: f32 = 8.;
const LINE_WIDTH: f32 = 2.;
const DOT_SIZE: f32 = 8.;
const RING_WIDTH: f32 = 2.;
const GRID_LINES: usize = 3;

/// Where the last paint put the chart, shared with the owning view.
pub type ChartBounds = Rc<Cell<Option<Bounds<Pixels>>>>;

pub struct Colors {
    pub line: Hsla,
    pub grid: Hsla,
    pub crosshair: Hsla,
    /// The surface behind the chart, for the ring around the hover dot.
    pub surface: Hsla,
}

pub struct PriceChart {
    points: Rc<[PricePoint]>,
    hover: Option<usize>,
    progress: f32,
    height: Pixels,
    colors: Colors,
    bounds: ChartBounds,
}

impl PriceChart {
    pub fn new(
        points: Rc<[PricePoint]>,
        height: Pixels,
        colors: Colors,
        bounds: ChartBounds,
    ) -> Self {
        Self {
            points,
            hover: None,
            progress: 1.,
            height,
            colors,
            bounds,
        }
    }

    pub fn hover(mut self, ix: Option<usize>) -> Self {
        self.hover = ix;
        self
    }

    /// How much of the line is drawn, 0 to 1.
    pub fn progress(mut self, progress: f32) -> Self {
        self.progress = progress.clamp(0., 1.);
        self
    }
}

/// The index of the point nearest to `x` (window coordinates) horizontally.
pub fn nearest(points: &[PricePoint], bounds: Bounds<Pixels>, x: Pixels) -> Option<usize> {
    let scale = Scale::new(points, bounds)?;
    let day = scale.day_at(x);
    points
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (f64::from(a.day) - day)
                .abs()
                .total_cmp(&(f64::from(b.day) - day).abs())
        })
        .map(|(i, _)| i)
}

/// Maps days and prices to positions inside `bounds`.
struct Scale {
    bounds: Bounds<Pixels>,
    first_day: f64,
    days: f64,
    low: f64,
    high: f64,
}

impl Scale {
    fn new(points: &[PricePoint], bounds: Bounds<Pixels>) -> Option<Self> {
        let first = points.first()?;
        let last = points.last()?;
        let (mut low, mut high) = points.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
            (lo.min(p.price), hi.max(p.price))
        });
        // A flat line sits in the middle; otherwise leave a little headroom.
        let pad = if high - low < 0.01 {
            (high * 0.1).max(0.05)
        } else {
            (high - low) * 0.08
        };
        low = (low - pad).max(0.);
        high += pad;
        Some(Self {
            bounds,
            first_day: f64::from(first.day),
            days: f64::from(last.day - first.day).max(1.),
            low,
            high,
        })
    }

    fn x(&self, day: i32) -> Pixels {
        let t = (f64::from(day) - self.first_day) / self.days;
        self.bounds.left() + self.bounds.size.width * t as f32
    }

    fn y(&self, price: f64) -> Pixels {
        let top = self.bounds.top() + px(INSET_Y);
        let height = self.bounds.size.height - px(2. * INSET_Y);
        let t = (price - self.low) / (self.high - self.low);
        top + height * (1. - t as f32)
    }

    fn day_at(&self, x: Pixels) -> f64 {
        let t = f64::from((x - self.bounds.left()) / self.bounds.size.width);
        self.first_day + t.clamp(0., 1.) * self.days
    }

    fn point(&self, p: &PricePoint) -> Point<Pixels> {
        point(self.x(p.day), self.y(p.price))
    }
}

impl IntoElement for PriceChart {
    type Element = Canvas<()>;

    fn into_element(self) -> Self::Element {
        let Self {
            points,
            hover,
            progress,
            height,
            colors,
            bounds: shared,
        } = self;
        canvas(
            move |bounds, _, _| shared.set(Some(bounds)),
            move |bounds, (), window, _| {
                // Recessive horizontal grid.
                for i in 0..GRID_LINES {
                    let t = (i as f32 + 0.5) / GRID_LINES as f32;
                    let y = bounds.top() + bounds.size.height * t;
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.left(), y), size(bounds.size.width, px(1.))),
                        colors.grid,
                    ));
                }
                let Some(scale) = Scale::new(&points, bounds) else {
                    return;
                };
                let mut line: Vec<Point<Pixels>> = points.iter().map(|p| scale.point(p)).collect();
                if line.len() == 1 {
                    // One day: a flat line across.
                    line = vec![
                        point(bounds.left(), line[0].y),
                        point(bounds.right(), line[0].y),
                    ];
                }

                // Clip the line at `progress` of the width, interpolating
                // the last segment so the reveal is smooth.
                let cut = bounds.left() + bounds.size.width * progress;
                let mut shown: Vec<Point<Pixels>> = Vec::with_capacity(line.len());
                for (i, p) in line.iter().enumerate() {
                    if p.x <= cut {
                        shown.push(*p);
                        continue;
                    }
                    if let Some(prev) = i.checked_sub(1).map(|j| line[j]) {
                        let t = (cut - prev.x) / (p.x - prev.x);
                        shown.push(point(cut, prev.y + (p.y - prev.y) * t));
                    }
                    break;
                }
                if shown.len() < 2 {
                    return;
                }

                // Area under the line, fading out toward the bottom.
                let bottom = bounds.bottom();
                let mut area = PathBuilder::fill();
                area.move_to(point(shown[0].x, bottom));
                for p in &shown {
                    area.line_to(*p);
                }
                area.line_to(point(shown[shown.len() - 1].x, bottom));
                area.close();
                if let Ok(path) = area.build() {
                    window.paint_path(
                        path,
                        linear_gradient(
                            180.,
                            linear_color_stop(colors.line.opacity(0.22), 0.),
                            linear_color_stop(colors.line.opacity(0.), 1.),
                        ),
                    );
                }

                let mut stroke = PathBuilder::stroke(px(LINE_WIDTH));
                stroke.move_to(shown[0]);
                for p in &shown[1..] {
                    stroke.line_to(*p);
                }
                if let Ok(path) = stroke.build() {
                    window.paint_path(path, colors.line);
                }

                // Crosshair and dot on the hovered day, once fully drawn.
                if let Some(p) = hover.filter(|_| progress >= 1.).and_then(|i| points.get(i)) {
                    let at = scale.point(p);
                    let at = if points.len() == 1 { line[0] } else { at };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(at.x - px(0.5), bounds.top()),
                            size(px(1.), bounds.size.height),
                        ),
                        colors.crosshair,
                    ));
                    let r = px(DOT_SIZE / 2. + RING_WIDTH);
                    window.paint_quad(
                        fill(
                            Bounds::new(point(at.x - r, at.y - r), size(r * 2., r * 2.)),
                            colors.line,
                        )
                        .corner_radii(Corners::all(r))
                        .border_widths(Edges::all(px(RING_WIDTH)))
                        .border_color(colors.surface),
                    );
                }
            },
        )
        .w_full()
        .h(height)
    }
}
