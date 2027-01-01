//! The patterns pressed into foils. They are sized in card widths, so that a
//! card looks the same in any resolution.

use std::f32::consts::TAU;

use scrollrack_core::model::Foiling;

use crate::noise::{nearest, random, smooth};

/// How a pixel of a foil takes the light.
#[derive(Clone, Copy)]
pub struct Grain {
    /// Where it is as far as the light's concerned. What's tilted towards the
    /// light catches it from afar, as if it were closer.
    pub at: (f32, f32),
    /// How far its color is ahead, where 1 is all the way round.
    pub hue: f32,
    /// How much of the light it gives back.
    pub gain: f32,
}

pub const FLAT: Grain = Grain {
    at: (0., 0.),
    hue: 0.,
    gain: 1.,
};

/// Each pixel's, for an image `width` pixels wide.
pub fn grain(foiling: Foiling, art: &[u8], width: usize) -> Vec<Grain> {
    // These give how far a place is tilted as its `at`.
    let pattern: fn(f32, f32) -> Grain = match foiling {
        Foiling::Traditional => traditional,
        Foiling::Etched => etched,
        Foiling::Silver => silver,
        Foiling::Rainbow => rainbow,
        Foiling::Surge => surge,
        Foiling::Ripple => ripple,
        Foiling::Halo => halo,
        Foiling::Galaxy => galaxy,
        Foiling::Dragonscale => dragonscale,
        Foiling::Textured => return textured(art, width),
        Foiling::Pictured | Foiling::Gilded => return pictured(art, width),
    };
    let scale = 1. / width as f32;
    (0..art.len() / 4)
        .map(|i| {
            let (x, y) = ((i % width) as f32 * scale, (i / width) as f32 * scale);
            let grain = pattern(x, y);
            let (across, down) = grain.at;
            Grain {
                at: (x + across, y + down),
                ..grain
            }
        })
        .collect()
}

/// From -1 to 1.
fn signed(unit: f32) -> f32 {
    2. * unit - 1.
}

/// Smooth, and slightly uneven.
fn traditional(x: f32, y: f32) -> Grain {
    Grain {
        hue: 0.25 * smooth(x * 2.5, y * 2.5, 1),
        ..FLAT
    }
}

/// Matte, with fine glitter: every speck faces its own way, and a few of them
/// right at you.
fn etched(x: f32, y: f32) -> Grain {
    let (cx, cy) = ((x * 400.) as i32, (y * 400.) as i32);
    let own = |n: u32| random(cx, cy, 60 + n);
    let glint = own(2).powi(8);
    Grain {
        at: (signed(own(0)) * 0.3, signed(own(1)) * 0.3),
        hue: 0.2 * smooth(x * 3., y * 3., 2) + 0.15 * own(3),
        gain: 0.55 + 0.35 * smooth(x * 90., y * 90., 3) + 1.3 * glint,
    }
}

fn silver(x: f32, y: f32) -> Grain {
    let uneven = smooth(x * 3., y * 3., 3);
    Grain {
        hue: 0.5 * uneven,
        gain: 0.9 + 0.2 * smooth(x * 240., y * 240., 4),
        ..FLAT
    }
}

fn rainbow(x: f32, y: f32) -> Grain {
    Grain {
        hue: 0.12 * smooth(x * 3., y * 3., 8),
        ..FLAT
    }
}

/// Streaks that run up to the right, slightly bent.
fn surge(x: f32, y: f32) -> Grain {
    // Along them, and across.
    let along = x * 0.74 - y * 0.67;
    let across = x * 0.67 + y * 0.74 + 0.02 * (along * 7.).sin();
    let wide = smooth(across * 13., along * 1.1, 9);
    let fine = smooth(across * 42., along * 2.6, 10);
    let streak = 0.65 * wide + 0.35 * fine;
    let light = ((streak - 0.3) * 2.2).clamp(0., 1.);
    let tilt = signed(streak) * 0.5;
    Grain {
        at: (tilt * 0.67, tilt * 0.74),
        hue: 0.8 * wide,
        gain: 0.3 + 1.1 * light,
    }
}

/// Rings that overlap their neighbors above and below, as of drops that fell
/// in water side by side.
fn ripple(x: f32, y: f32) -> Grain {
    const APART: (f32, f32) = (0.74, 0.59);
    let (x, y) = (x - 0.5, y - 0.46);
    let (cx, cy) = ((x / APART.0).round(), (y / APART.1).round());
    let mut all = Grain { gain: 0.5, ..FLAT };
    for (i, j) in (-1..=1).flat_map(|i| [(i, -1), (i, 0), (i, 1)]) {
        let dx = x - (cx + i as f32) * APART.0;
        let dy = y - (cy + j as f32) * APART.1;
        let far = (dx * dx + dy * dy).sqrt().max(0.001);
        let ring = |radius: f32, width: f32| {
            let off = (far - radius) / width;
            1. / (1. + off * off * off * off)
        };
        let light = ring(0.335, 0.011) + 0.4 * ring(0.385, 0.009);
        all.at.0 += dx / far * light * 0.35;
        all.at.1 += dy / far * light * 0.35;
        all.hue += light * (0.5 + 0.8 * (dx - dy) / far);
        all.gain += 1.5 * light;
    }
    all.gain *= 0.85 + 0.3 * random((x * 350.) as i32, (y * 350.) as i32, 11);
    all
}

/// Marbled, as of oil on water.
fn halo(x: f32, y: f32) -> Grain {
    let two = |x: f32, y: f32, salt: u32| (smooth(x, y, salt), smooth(x, y, salt + 1));
    let (ax, ay) = two(x * 1.9, y * 1.5, 20);
    let (bx, by) = two(x * 1.5 + 2.4 * ax, y * 1.2 + 2.4 * ay, 22);
    let high = smooth(x * 1.2 + 1.7 * bx, y * 0.9 + 1.7 * by, 24);
    let vein = (high * 7. * TAU).sin();
    Grain {
        at: (vein * 0.28, vein * 0.2),
        hue: 2.2 * high + 0.15 * vein,
        gain: 0.65 + 0.5 * vein,
    }
}

/// A sky of dust, small stars and a few planets.
fn galaxy(x: f32, y: f32) -> Grain {
    let sheen = Grain {
        hue: 0.3 * smooth(x * 2., y * 2., 16),
        gain: 0.7,
        ..FLAT
    };
    // Those in view, in cells of this size, and how big they are in them.
    let find = |cells: f32, salt: u32, often: f32, size: (f32, f32)| {
        let star = nearest(x * cells, y * cells, 0.7, salt);
        let (cx, cy) = star.cell;
        let own = move |n: u32| random(cx, cy, salt + 2 + n);
        let size = size.0 + (size.1 - size.0) * own(1);
        let (dx, dy) = (star.away.0.abs(), star.away.1.abs());
        // Some are round, the others have four points.
        let far = match own(2) < 0.6 {
            true => (dx * dx + dy * dy).sqrt(),
            false => (dx.sqrt() + dy.sqrt()).powi(2) * 0.8,
        };
        let light = ((size - far) / cells * 500.).clamp(0., 1.);
        (own(0) < often && light > 0.).then(|| Grain {
            at: (signed(own(3)) * 0.5 * light, signed(own(4)) * 0.5 * light),
            hue: own(5) + 0.2 * star.away.1 / size,
            gain: 0.7 + 3.3 * light,
        })
    };
    find(5., 100, 0.25, (0.06, 0.13))
        .or_else(|| find(13., 110, 0.5, (0.1, 0.2)))
        .or_else(|| find(34., 120, 0.5, (0.12, 0.24)))
        .or_else(|| find(85., 130, 0.45, (0.2, 0.34)))
        .unwrap_or(sheen)
}

/// A dragon's hide: scales, and dark gaps between them.
fn dragonscale(x: f32, y: f32) -> Grain {
    let (x, y) = (x * 13. + 0.6 * (y * 5.).sin(), y * 18. + 3. * x);
    // Every other row is half a scale further.
    let x = x + 0.5 * (y.floor() as i32).rem_euclid(2) as f32;
    let scale = nearest(x, y, 0.55, 17);
    let (cx, cy) = scale.cell;
    let own = |n: u32| random(cx, cy, 40 + n);
    let inside = ((scale.margin - 0.16) * 9.).clamp(0., 1.);
    let (dx, dy) = scale.away;
    Grain {
        at: (
            signed(own(0)) * 0.2 - dx * 0.15,
            signed(own(1)) * 0.2 - dy * 0.15,
        ),
        hue: 0.35 * own(2),
        gain: (1. + 0.6 * own(3)) * inside + 0.05,
    }
}

/// The picture is of the foil itself, pattern and all. What stands out in it
/// catches the light apart from what's around it.
fn pictured(art: &[u8], width: usize) -> Vec<Grain> {
    let height = art.len() / 4 / width;
    let bright: Vec<f32> = (art.as_chunks::<4>().0.iter())
        .map(|p| (0.15 * p[0] as f32 + 0.55 * p[1] as f32 + 0.3 * p[2] as f32) / 255.)
        .collect();
    let reach = (width / 60).max(1);
    let around = blur(&bright, width, height, reach);
    // Without the noise of a scan.
    let clean = blur(&bright, width, height, (width / 400).max(1));
    let out: Vec<f32> = (clean.iter().zip(around)).map(|(b, a)| b - a).collect();
    // Patterns are faint. Where a lot stands out it's an outline in the art,
    // or text, and those would only get a colored rim.
    let busy: Vec<f32> = out.iter().map(|out| out.abs()).collect();
    let busy = blur(&busy, width, height, reach);
    let scale = 1. / width as f32;
    (out.iter().zip(busy).enumerate())
        .map(|(i, (out, busy))| {
            let (x, y) = ((i % width) as f32 * scale, (i / width) as f32 * scale);
            let calm = 1. / (1. + (busy * 18.).powi(4));
            let out = (out * 8.).clamp(-1., 1.) * calm;
            // The faintest is mostly noise.
            let out = out * out.abs() / (out.abs() + 0.2);
            Grain {
                at: (x + out * 0.35, y + out * 0.35),
                hue: 0.25 * smooth(x * 2.5, y * 2.5, 1) + 0.3 * out,
                gain: 0.8 + 1.4 * out * out,
            }
        })
        .collect()
}

/// Each place's average with those up to `reach` away, across and down.
fn blur(of: &[f32], width: usize, height: usize, reach: usize) -> Vec<f32> {
    // Across, and turned on its side. Twice is both ways, and upright again.
    let pass = |of: &[f32], width: usize, height: usize| {
        let mut out = vec![0.; of.len()];
        for (y, row) in of.chunks_exact(width).enumerate() {
            let mut sum: f32 = row[..reach.min(width)].iter().sum();
            for x in 0..width {
                if x + reach < width {
                    sum += row[x + reach];
                }
                if x > reach {
                    sum -= row[x - reach - 1];
                }
                let count = (x + reach).min(width - 1) + 1 - x.saturating_sub(reach);
                out[x * height + y] = sum / count as f32;
            }
        }
        out
    };
    pass(&pass(of, width, height), height, width)
}

/// Engraved lines that bend around what's on the card.
fn textured(art: &[u8], width: usize) -> Vec<Grain> {
    const CELLS: usize = 40;
    let height = art.len() / 4 / width;
    let cell = width.div_ceil(CELLS).max(1);
    // How bright the art is, roughly.
    let rows = height.div_ceil(cell);
    let mut rough = vec![(0u32, 0u32); CELLS * rows];
    for (i, pixel) in art.as_chunks::<4>().0.iter().enumerate() {
        let (sum, count) = &mut rough[i / width / cell * CELLS + i % width / cell];
        *sum += u32::from(pixel[1]);
        *count += 1;
    }
    let at = |x: usize, y: usize| {
        let (sum, count) = rough[y.min(rows - 1) * CELLS + x.min((width - 1) / cell)];
        sum as f32 / (count.max(1) * 255) as f32
    };
    let scale = 1. / width as f32;
    (0..art.len() / 4)
        .map(|i| {
            let (px, py) = (i % width, i / width);
            let (x, y) = (px as f32 / cell as f32, py as f32 / cell as f32);
            let (cx, cy) = (x as usize, y as usize);
            let (tx, ty) = (x - cx as f32, y - cy as f32);
            let top = at(cx, cy) + (at(cx + 1, cy) - at(cx, cy)) * tx;
            let bottom = at(cx, cy + 1) + (at(cx + 1, cy + 1) - at(cx, cy + 1)) * tx;
            let bright = top + (bottom - top) * ty;

            let (x, y) = (px as f32 * scale, py as f32 * scale);
            let line = ((y * 70. + x * 12. + bright * 7.) * TAU).sin();
            Grain {
                at: (x + line * 0.06, y + line * 0.14),
                hue: 0.5 * bright,
                gain: 0.85 + 0.28 * line,
            }
        })
        .collect()
}
