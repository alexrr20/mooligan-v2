//! Foil cards: their images with the foil on them ([`scrollrack_foil`]).
//!
//! In lists the light is always in the same place, so [`FoiledImage`] is an
//! image like any other, made once. On an open card it follows the pointer:
//! [`Shine`].

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::ElementExt as _;
use gpui_kit::{
    App, AppContext as _, Asset, Bounds, Context, ImageAssetLoader, ImageCacheError,
    InteractiveElement as _, IntoElement, MouseMoveEvent, ObjectFit, ParentElement as _, Pixels,
    Render, RenderImage, Resource, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Task, TestSupportExt as _, Window, div, img, px,
};
use image::{Frame, RgbaImage};
use scrollrack_core::model::Foiling;
use scrollrack_foil::{Foil, Light};

/// A card's image file with a foil on it.
pub type FoilSource = (Arc<Path>, Foiling);

/// Loads a [`FoilSource`], with the light where it is for cards in a list.
pub enum FoiledImage {}

impl Asset for FoiledImage {
    type Source = FoilSource;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        source: FoilSource,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let card = FoilCard::load(source, cx);
        async move { Ok(card.await?.lit(Light::REST)) }
    }
}

/// An image ready to be painted with the light anywhere.
struct FoilCard {
    foil: Foil,
    size: (u32, u32),
}

impl FoilCard {
    fn load(
        (path, foiling): FoilSource,
        cx: &mut App,
    ) -> impl Future<Output = Result<FoilCard, ImageCacheError>> + Send + 'static {
        let image = ImageAssetLoader::load(Resource::Path(path), cx);
        async move {
            let image = image.await?;
            let size = image.size(0).map(|side| side.0 as u32);
            let pixels = image.as_bytes(0).unwrap_or_default().to_vec();
            if pixels.is_empty() {
                return Err(ImageCacheError::Asset("an empty image".into()));
            }
            Ok(FoilCard {
                foil: Foil::new(foiling, pixels, size.width as usize),
                size: (size.width, size.height),
            })
        }
    }

    fn lit(&self, light: Light) -> Arc<RenderImage> {
        let (width, height) = self.size;
        let pixels = RgbaImage::from_raw(width, height, self.foil.paint(light))
            .expect("as many pixels as the image had");
        Arc::new(RenderImage::new(vec![Frame::new(pixels)]))
    }
}

/// How quickly the light follows the pointer: most of the way in this time.
const FOLLOW: Duration = Duration::from_millis(90);
/// The light is there when it's this close, in card widths.
const THERE: f32 = 0.003;

/// The foil of the open card, which the light moves over along with the
/// pointer. Without the pointer on it, it's the same as in a list.
///
/// Every step is painted in the background and shown once it's there, one at
/// a time. So a slow computer shows fewer of them, and nothing waits for it.
pub struct Shine {
    source: FoilSource,
    /// The card as in a list.
    still: Arc<RenderImage>,
    radius: Pixels,
    bounds: Bounds<Pixels>,
    card: Option<Arc<FoilCard>>,
    /// Loading that, or painting the next step.
    work: Option<Task<()>>,
    /// Where the pointer is on the card, if it is.
    pointer: Option<Light>,
    /// Where the light is, and the card in it, unless that's `still`.
    light: Light,
    lit: Option<Arc<RenderImage>>,
    /// When the light last moved on, if it's on its way.
    moved: Option<Instant>,
}

impl Shine {
    pub fn new(source: FoilSource, still: Arc<RenderImage>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| this.show(None, cx)).detach();
        Shine {
            source,
            still,
            radius: px(0.),
            bounds: Bounds::default(),
            card: None,
            work: None,
            pointer: None,
            light: Light::REST,
            lit: None,
            moved: None,
        }
    }

    /// Called by the parent while it renders, so this view is about to render
    /// too; no notify needed.
    pub fn set_radius(&mut self, radius: Pixels) {
        self.radius = radius;
    }

    pub fn source(&self) -> &FoilSource {
        &self.source
    }

    /// Where the light is.
    #[cfg(test)]
    pub fn light(&self) -> Light {
        self.light
    }

    /// Whether it shows anything but the card as in a list.
    #[cfg(test)]
    pub fn is_lit(&self) -> bool {
        self.lit.is_some()
    }

    fn show(&mut self, lit: Option<Arc<RenderImage>>, cx: &mut App) {
        if let Some(before) = std::mem::replace(&mut self.lit, lit) {
            cx.drop_image(before, None);
        }
    }

    fn point(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        // It's only for show, so it doesn't move for those who'd rather not.
        if cx.reduce_motion() || self.bounds.is_empty() {
            return;
        }
        let on = event.position - self.bounds.origin;
        self.pointer = Some(Light {
            x: on.x / self.bounds.size.width,
            y: on.y / self.bounds.size.height,
        });
        cx.notify();
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        self.pointer = None;
        cx.notify();
    }

    /// Paint the next step of the light's way, unless one is being painted.
    /// Once per frame.
    fn advance(&mut self, window: &Window, cx: &mut Context<Self>) {
        // That can be turned on with the light on its way.
        if cx.reduce_motion() {
            self.pointer = None;
            self.light = Light::REST;
            self.moved = None;
            // A step still being painted would show the light again.
            self.work = None;
            return self.show(None, cx);
        }
        let to = self.pointer.unwrap_or(Light::REST);
        if self.work.is_some() || self.light == to {
            return;
        }
        let Some(card) = self.card.clone() else {
            let card = FoilCard::load(self.source.clone(), cx);
            let card = cx.background_spawn(card);
            self.work = Some(cx.spawn(async move |this, cx| {
                let Ok(card) = card.await else { return };
                let _ = this.update(cx, |this, cx| {
                    this.card = Some(Arc::new(card));
                    this.work = None;
                    cx.notify();
                });
            }));
            return;
        };
        let now = cx.background_executor().now();
        // It sets off at the pace of a frame.
        let since = (self.moved).map_or(Duration::from_millis(16), |at| now.duration_since(at));
        if since.is_zero() {
            return window.request_animation_frame();
        }
        let part = 1. - (-since.as_secs_f32() / FOLLOW.as_secs_f32()).exp();
        let (dx, dy) = (to.x - self.light.x, to.y - self.light.y);
        let there = dx.abs().max(dy.abs()) < THERE;
        self.light = match there {
            true => to,
            false => Light {
                x: self.light.x + dx * part,
                y: self.light.y + dy * part,
            },
        };
        self.moved = (!there).then_some(now);
        let light = self.light;
        if light == Light::REST {
            return self.show(None, cx);
        }
        let lit = cx.background_spawn(async move { card.lit(light) });
        self.work = Some(cx.spawn(async move |this, cx| {
            let lit = lit.await;
            let _ = this.update(cx, |this, cx| {
                this.show(Some(lit), cx);
                this.work = None;
                cx.notify();
            });
        }));
    }
}

impl Render for Shine {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.advance(window, cx);
        let this = cx.weak_entity();
        div()
            .id("card-foil")
            .size_full()
            .on_prepaint(move |bounds, _, cx| {
                let _ = this.update(cx, |this, _| this.bounds = bounds);
            })
            .on_mouse_move(cx.listener(|this, event, _, cx| this.point(event, cx)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered {
                    this.leave(cx);
                }
            }))
            .child(
                img(self.lit.clone().unwrap_or_else(|| self.still.clone()))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .rounded(self.radius),
            )
            .test_support()
    }
}
