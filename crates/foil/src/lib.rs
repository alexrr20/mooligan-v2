//! Foil on card images, painted into their pixels. It shines through the
//! card's own colors, as on a real one: a layer on top would hide the art.
//!
//! A [`Foil`] is made once for an image and then [painted](Foil::paint) for
//! wherever the light is, which takes a few milliseconds. What makes one foil
//! unlike another is its [`Look`], and its [`grain`](grain()): which way each
//! pixel is tilted to the light.
//!
//! In a crate of its own so that it's optimized in debug builds too.

mod grain;
mod noise;

use grain::{Grain, grain};
use scrollrack_core::model::Foiling;

/// Where the light falls on a card, from its top left corner at 0, 0 to the
/// bottom right one at 1, 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    pub x: f32,
    pub y: f32,
}

impl Light {
    /// Where it is for cards that just lie there.
    pub const REST: Light = Light { x: 0.3, y: 0.22 };
}

/// How a foil takes the light.
struct Look {
    /// How many times the colors go by across the card.
    bands: f32,
    /// How much they go down it rather than across.
    slant: f32,
    /// From gray at 0 to the rainbow at 1.
    color: f32,
    /// What it's made of, as red, green and blue.
    metal: [f32; 3],
    /// How strong it is away from the light, and where that falls.
    strength: (f32, f32),
    /// How bright the light itself is on it.
    gloss: f32,
}

const WHITE: [f32; 3] = [1., 1., 1.];

/// The brightness of foil without colors.
const GRAY: f32 = 0.62;

fn look(foiling: Foiling) -> Look {
    let plain = Look {
        bands: 1.,
        slant: 0.7,
        color: 0.8,
        metal: WHITE,
        strength: (0.24, 0.6),
        gloss: 0.5,
    };
    match foiling {
        Foiling::Traditional => plain,
        Foiling::Etched => Look {
            bands: 0.6,
            color: 0.35,
            metal: [1.15, 1.08, 0.95],
            strength: (0.3, 0.75),
            gloss: 0.5,
            ..plain
        },
        Foiling::Silver => Look {
            bands: 1.6,
            color: 0.06,
            metal: [1.2, 1.3, 1.4],
            strength: (0.35, 0.75),
            gloss: 0.5,
            ..plain
        },
        Foiling::Gilded => Look {
            bands: 1.2,
            color: 0.15,
            metal: [1.35, 1.1, 0.6],
            strength: (0.25, 0.7),
            gloss: 0.5,
            ..plain
        },
        Foiling::Rainbow => Look {
            bands: 1.7,
            slant: 0.45,
            color: 1.,
            strength: (0.4, 0.7),
            ..plain
        },
        Foiling::Surge => Look {
            bands: 0.8,
            strength: (0.35, 0.75),
            ..plain
        },
        Foiling::Ripple => Look {
            bands: 0.5,
            color: 1.,
            strength: (0.25, 0.5),
            gloss: 0.3,
            ..plain
        },
        Foiling::Halo => Look {
            bands: 0.5,
            strength: (0.4, 0.7),
            gloss: 0.4,
            ..plain
        },
        Foiling::Galaxy => Look {
            bands: 1.1,
            strength: (0.3, 0.6),
            gloss: 0.4,
            ..plain
        },
        Foiling::Dragonscale => Look {
            bands: 0.8,
            color: 0.35,
            strength: (0.2, 0.85),
            gloss: 0.45,
            ..plain
        },
        Foiling::Textured => Look {
            bands: 0.9,
            strength: (0.3, 0.7),
            ..plain
        },
        Foiling::Pictured => Look {
            strength: (0.22, 0.65),
            gloss: 0.3,
            ..plain
        },
    }
}

/// A card's image with foil on it.
pub struct Foil {
    look: Look,
    /// Height over width.
    aspect: f32,
    /// Blue, green, red and alpha of each pixel.
    art: Vec<u8>,
    grain: Vec<Grain>,
}

impl Foil {
    /// `art` is an image `width` pixels wide: blue, green, red and alpha of
    /// each, row by row.
    pub fn new(foiling: Foiling, art: Vec<u8>, width: usize) -> Foil {
        let grain = grain(foiling, &art, width);
        Foil {
            look: look(foiling),
            aspect: (grain.len() / width) as f32 / width as f32,
            art,
            grain,
        }
    }

    /// The pixels with the light there, laid out like those of the image.
    pub fn paint(&self, light: Light) -> Vec<u8> {
        let mut out = vec![0; self.art.len()];
        let light = (light.x, light.y * self.aspect);
        let (blocks, rest) = out.as_chunks_mut().0.as_chunks_mut();
        let (art, art_rest) = self.art.as_chunks().0.as_chunks();
        let (grain, grain_rest) = self.grain.as_chunks();
        for ((out, art), grain) in blocks.iter_mut().zip(art).zip(grain) {
            *out = paint(&self.look, light, art, grain);
        }
        // Less than a block: filled up with whatever.
        let mut last = ([[0; 4]; BLOCK], [grain::FLAT; BLOCK]);
        last.0[..art_rest.len()].copy_from_slice(art_rest);
        last.1[..grain_rest.len()].copy_from_slice(grain_rest);
        let last = paint(&self.look, light, &last.0, &last.1);
        rest.copy_from_slice(&last[..rest.len()]);
        out
    }
}

/// How many pixels are painted at once. This is where the time goes, and a
/// processor does a step for several of them in the time it does it for one.
const BLOCK: usize = 8;

type Lanes = [f32; BLOCK];

#[inline(always)]
fn each<T>(of: impl FnMut(usize) -> T) -> [T; BLOCK] {
    std::array::from_fn(of)
}

/// Some pixels side by side. All distances are in card widths.
#[inline(always)]
fn paint(
    look: &Look,
    light: (f32, f32),
    art: &[[u8; 4]; BLOCK],
    grain: &[Grain; BLOCK],
) -> [[u8; 4]; BLOCK] {
    let (away, near) = look.strength;
    let dx = each(|i| grain[i].at.0 - light.0);
    let dy = each(|i| grain[i].at.1 - light.1);
    let gain = each(|i| grain[i].gain);
    let hue = each(|i| grain[i].hue);
    let reach = each(|i| 1. / (1. + 5. * (dx[i] * dx[i] + dy[i] * dy[i])));
    let shine = each(|i| least(gain[i] * (away + (near - away) * reach[i]), 1.));
    let gloss = each(|i| gain[i] * look.gloss * reach[i] * reach[i] * reach[i]);
    let at = each(|i| (dx[i] + dy[i] * look.slant) * look.bands + hue[i]);

    let ink = |channel: usize| each(|i| f32::from(art[i][channel]) * (1. / 255.));
    let (blue, green, red) = (ink(0), ink(1), ink(2));
    // Ink hides the foil below it, and the darker it is the more.
    let bare = each(|i| 0.12 + 0.88 * (0.15 * blue[i] + 0.55 * green[i] + 0.3 * red[i]));
    let lit = |ink: Lanes, metal: f32, third: f32| {
        let wave = each(|i| wave(at[i] + third));
        let color = each(|i| metal * (GRAY + look.color * (wave[i] - GRAY)));
        // White takes on the color, and what's darker lights up in it.
        let tinted = each(|i| ink[i] * (1. - 0.68 * shine[i] * (1. - color[i])));
        let added = each(|i| (shine[i] * color[i] * 0.75 + gloss[i] * metal) * bare[i]);
        let all = each(|i| tinted[i] + (1. - tinted[i]) * least(added[i], 1.));
        each(|i| (all[i] * 255. + 0.5) as u8)
    };
    let blue = lit(blue, look.metal[2], 2. / 3.);
    let green = lit(green, look.metal[1], 1. / 3.);
    let red = lit(red, look.metal[0], 0.);
    each(|i| [blue[i], green[i], red[i], art[i][3]])
}

/// [`f32::min`] is a function call on some processors.
#[inline(always)]
fn least(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

/// From 0 to 1 and back as `at` goes up by 1. Three of these, a third apart,
/// are a rainbow.
#[inline(always)]
fn wave(at: f32) -> f32 {
    // Not `fract`, which is a function call on older processors.
    let at = at + 64.;
    let part = 2. * (at - at as i32 as f32) - 1.;
    let arc = 1. - part * part;
    arc * arc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not a multiple of [`BLOCK`].
    const WIDTH: usize = 61;
    const HEIGHT: usize = 85;

    /// From dark to bright, a little see-through.
    fn card() -> Vec<u8> {
        (0..WIDTH * HEIGHT)
            .flat_map(|i| {
                let bright = (i % WIDTH * 4) as u8;
                [bright, bright / 2 + 60, bright, 200]
            })
            .collect()
    }

    fn painted(foiling: Foiling, light: Light) -> Vec<u8> {
        Foil::new(foiling, card(), WIDTH).paint(light)
    }

    /// How far apart two pictures are, on average, of 255.
    fn apart(a: &[u8], b: &[u8]) -> f32 {
        assert_eq!(a.len(), b.len());
        let sum: u32 = a
            .iter()
            .zip(b)
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        sum as f32 / a.len() as f32
    }

    #[test]
    fn no_two_foils_look_the_same() {
        let all = Foiling::ALL.map(|foiling| painted(foiling, Light::REST));
        for (i, a) in all.iter().enumerate() {
            assert!(apart(a, &card()) > 4., "{:?} shows", Foiling::ALL[i]);
            for (j, b) in all.iter().enumerate().skip(i + 1) {
                let pair = (Foiling::ALL[i], Foiling::ALL[j]);
                assert!(apart(a, b) > 3., "{pair:?}: {}", apart(a, b));
            }
        }
    }

    #[test]
    fn they_all_follow_the_light() {
        for foiling in Foiling::ALL {
            let moved = painted(foiling, Light { x: 0.9, y: 0.8 });
            let by = apart(&painted(foiling, Light::REST), &moved);
            assert!(by > 2., "{foiling:?}: {by}");
        }
    }

    #[test]
    fn every_pixel_keeps_its_place_and_alpha() {
        let out = painted(Foiling::Traditional, Light::REST);
        assert_eq!(out.len(), WIDTH * HEIGHT * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 200));
        // It gets brighter to the right as before, up to the last column.
        let row = &out[out.len() - WIDTH * 4..];
        assert!(row[WIDTH * 4 - 3] > row[1] + 80);
    }
}
