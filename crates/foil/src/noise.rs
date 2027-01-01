//! Randomness that's the same every time, by place.

/// A random number from 0 to 1 for a cell of a grid.
pub fn random(x: i32, y: i32, salt: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1)
        ^ (y as u32).wrapping_mul(0x85eb_ca77)
        ^ salt.wrapping_mul(0xc2b2_ae3d);
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    (h ^ (h >> 15)) as f32 * (1. / u32::MAX as f32)
}

/// Random numbers from 0 to 1 that change smoothly from cell to cell.
pub fn smooth(x: f32, y: f32, salt: u32) -> f32 {
    let (cx, cy) = (x.floor(), y.floor());
    let ease = |t: f32| t * t * (3. - 2. * t);
    let (tx, ty) = (ease(x - cx), ease(y - cy));
    let at = |dx, dy| random(cx as i32 + dx, cy as i32 + dy, salt);
    let top = at(0, 0) + (at(1, 0) - at(0, 0)) * tx;
    let bottom = at(0, 1) + (at(1, 1) - at(0, 1)) * tx;
    top + (bottom - top) * ty
}

/// The nearest of points that are spread out, one in each cell of a grid.
/// They are anywhere in it if `loose` is 1, and in its middle if it's 0.
pub struct Nearest {
    /// Its cell.
    pub cell: (i32, i32),
    /// The way to it.
    pub away: (f32, f32),
    /// How much further the one after it is.
    pub margin: f32,
}

pub fn nearest(x: f32, y: f32, loose: f32, salt: u32) -> Nearest {
    let (cx, cy) = (x.floor() as i32, y.floor() as i32);
    let (mut best, mut second) = (f32::MAX, f32::MAX);
    let (mut cell, mut away) = ((cx, cy), (0., 0.));
    let place = |x, y, salt| 0.5 + (random(x, y, salt) - 0.5) * loose;
    for ny in cy - 1..=cy + 1 {
        for nx in cx - 1..=cx + 1 {
            let dx = nx as f32 + place(nx, ny, salt) - x;
            let dy = ny as f32 + place(nx, ny, salt + 1) - y;
            let far = (dx * dx + dy * dy).sqrt();
            if far < best {
                second = best;
                (best, cell, away) = (far, (nx, ny), (dx, dy));
            } else if far < second {
                second = far;
            }
        }
    }
    let margin = second - best;
    Nearest { cell, away, margin }
}
